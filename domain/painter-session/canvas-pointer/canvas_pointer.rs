//! Per-hand pointer stroke lifecycle on the paint canvas: press dispatch,
//! drag continuation, and release commit — written once, shared by both
//! hands.
//!
//! This encapsulation owns the in-progress stroke state (the lasso bound,
//! the selection stroke, each hand's staged image-stroke start, and each
//! hand's last drag position) and the per-tool dispatch across the three
//! pointer phases. The entrypoint keeps only what is genuinely screen-space:
//! hit testing (command bar, module captures, drawing-space gizmos) and
//! typing-session keyboard ownership, which it installs from
//! [`TypingSessionBegin`] when the text tool starts a session.
//!
//! Dispatch rules, one copy for both hands:
//! - Selection target: the lasso records its bound on press and selects the
//!   enclosed region on release; every other tool extends a selection stroke
//!   per position through `selection_points_for_hand`.
//! - Image target: the text tool begins a typing session on press; the lasso
//!   records its bound and fills on release through `apply_lasso_for_hand`;
//!   every other tool stages dabs through `stage_image_edit_chunk` and
//!   commits once on release (one undo per stroke).
//!
//! Invariants:
//! - A press begins at most one stroke kind for the pressing hand.
//! - A stroke only responds to drags from its owning hand.
//! - A release commits each hand's work exactly once; a lasso release is the
//!   only image-target edit that does not flow through the staged-patch
//!   commit (it paints directly, then the staged commit is a no-op).
//! - Cancelling (command bar or module capture) clears the in-progress
//!   strokes and the cancelling hand's drag position, never staged starts.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use anyhow::Error;
use thaum_renderer_domain::CellFacing;
use thaum_renderer_domain::{
    project_world_relative_to_view, shape_fade::fade::ShapeFade, unproject_view_relative_to_world,
    CameraViewOrientation, Cell, CellColor, CellGraphic, CellGroup, CellPoint, DoubleClick,
    ViewRelativePoint, WorldPoint,
};

use crate::{
    brush::{self, Canvas, PaintedCell},
    clipboard::WorldCopyData,
    detailer_stroke::{DetailerSession, DetailerStroke},
    fill::CanvasBounds,
    interp_raster::lerp_channel,
    lasso_stroke::{
        build_lasso_path_cell_group, build_lasso_preview_cell_groups, LassoPreviewCell, LassoStroke,
    },
    legacy_indexed_palette::nearest_indexed_rgb,
    paint_color::PaintColor,
    painter_tools::shared::{drag_behavior, selection_behavior, DragBehavior},
    render_space::resolve_painted_shader_stack,
    selection_state::{PainterSelection, SelectionMode},
    selection_stroke::{build_plane_selection_cell_groups, interpolate_cell_path, SelectionStroke},
    session_document::{
        commit_layer_origin, commit_move_offset, commit_selection_channel,
        commit_staged_paint_stroke, stage_image_edit_chunk, stage_painted_cells_chunk,
    },
    storage::{SharedDocumentPaths, SharedDocumentRuntime},
    text_entry::TextEntryState,
    tool_state::DetailerMode,
    tool_state::{PaintHand, PaintTarget, ToolState},
    vector_construction::{
        build_vector_preview_cell_groups, commit_vector_construction, vector_preview_cells,
        HandleEnd, VectorConstruction, VectorSelection,
    },
};

/// The canvas block plus snapshot a stroke started against; release diffs
/// from it to produce one committed patch set.
pub type StrokeStart = (Canvas, String);

/// Live stamp hover state: the hand equipping the stamp, the canvas cell it
/// would stamp at, and that hand user's clipboard payload. The entrypoint
/// refreshes it every frame from the cursor; the overlay consumes it for the
/// two-phase paste preview while the press commits through the same payload.
#[derive(Debug, Clone)]
pub struct StampHover {
    pub hand: PaintHand,
    pub anchor: CellPoint,
    pub data: WorldCopyData,
}

/// Accumulated view-space drag displacement that rebases when a drag frame
/// reports a changed camera orientation — the shared drag machinery behind
/// both move behaviors. With an unchanged orientation each frame's world
/// delta is exact cursor motion, depth included, so a focus-depth scroll
/// mid-drag carries the landing plane with it. When the orientation changed,
/// the offset rebases into the new view basis (the displacement the user saw
/// survives, rotated) and the anchor resets, because the world point under a
/// still cursor jumps on re-basing — that jump is noise, not motion.
#[derive(Debug, Clone)]
pub struct DragOffset {
    anchor: CellPoint,
    orientation: CameraViewOrientation,
    offset: ViewRelativePoint,
}

impl DragOffset {
    pub fn new(origin: CellPoint, orientation: CameraViewOrientation) -> Self {
        Self {
            anchor: origin,
            orientation,
            offset: ViewRelativePoint {
                right: 0,
                up: 0,
                depth: 0,
            },
        }
    }

    pub fn drag_to(&mut self, position: CellPoint, orientation: CameraViewOrientation) {
        if orientation != self.orientation {
            let world = unproject_view_relative_to_world(
                self.orientation,
                WorldPoint::origin(),
                self.offset,
            );
            self.offset = project_world_relative_to_view(orientation, WorldPoint::origin(), world);
            self.anchor = position;
        } else if position != self.anchor {
            let delta = project_world_relative_to_view(
                orientation,
                WorldPoint::origin(),
                WorldPoint {
                    x: position.x - self.anchor.x,
                    y: position.y - self.anchor.y,
                    z: position.z - self.anchor.z,
                },
            );
            self.offset.right += delta.right;
            self.offset.up += delta.up;
            self.offset.depth += delta.depth;
            self.anchor = position;
        }
        self.orientation = orientation;
    }

    /// The commit's 3D world displacement: the accumulated view-space
    /// offset unprojected through the orientation it accumulated in.
    pub fn world_offset(&self) -> (i32, i32, i32) {
        let world =
            unproject_view_relative_to_world(self.orientation, WorldPoint::origin(), self.offset);
        (world.x, world.y, world.z)
    }
}

/// One in-progress selection move: the acting hand, the press cell, the
/// plane-selection points captured at press, and the non-blank content
/// under them. The drag offset accumulates in view space and rebases
/// whenever a drag frame reports a changed camera orientation, so a
/// mid-drag swing/roll re-aims the displacement with the view and a
/// mid-drag focus-depth scroll lands the content at the new depth.
/// Release commits the whole move — clear the origin area, paste the
/// content at its translated position, re-anchor the selection there — as
/// one bounded undoable op.
#[derive(Debug, Clone)]
pub struct MoveStroke {
    pub hand: PaintHand,
    pub origin: CellPoint,
    pub origin_points: Vec<CellPoint>,
    pub content: Vec<(CellPoint, PaintedCell)>,
    offset: DragOffset,
}

impl MoveStroke {
    pub fn new(
        hand: PaintHand,
        origin: CellPoint,
        origin_points: Vec<CellPoint>,
        content: Vec<(CellPoint, PaintedCell)>,
        orientation: CameraViewOrientation,
    ) -> Self {
        Self {
            hand,
            origin,
            origin_points,
            content,
            offset: DragOffset::new(origin, orientation),
        }
    }

    pub fn drag_to(&mut self, position: CellPoint, orientation: CameraViewOrientation) {
        self.offset.drag_to(position, orientation);
    }

    pub fn world_offset(&self) -> (i32, i32, i32) {
        self.offset.world_offset()
    }
}

/// One in-progress vector move: a no-selection move drag that offsets
/// the active layer's render position (its `move` property block)
/// without touching raster data. Same drag machinery as the raster
/// selection move; release commits the whole delta as one move-offset
/// edit.
#[derive(Debug, Clone)]
pub struct VectorMoveStroke {
    pub hand: PaintHand,
    offset: DragOffset,
}

impl VectorMoveStroke {
    pub fn new(hand: PaintHand, origin: CellPoint, orientation: CameraViewOrientation) -> Self {
        Self {
            hand,
            offset: DragOffset::new(origin, orientation),
        }
    }

    pub fn drag_to(&mut self, position: CellPoint, orientation: CameraViewOrientation) {
        self.offset.drag_to(position, orientation);
    }

    pub fn world_offset(&self) -> (i32, i32, i32) {
        self.offset.world_offset()
    }
}

impl MoveStroke {
    /// The release commit's cell changes: clear every captured origin point,
    /// then paste the captured content at its translated position. Clearing
    /// runs first so a move that overlaps its own origin lands correctly.
    pub fn commit_changes(&self) -> Vec<(CellPoint, Option<PaintedCell>)> {
        let (dx, dy, dz) = self.world_offset();
        let mut changes: Vec<_> = self
            .origin_points
            .iter()
            .map(|point| (*point, None))
            .collect();
        changes.extend(self.content.iter().map(|(point, cell)| {
            (
                CellPoint {
                    x: point.x + dx,
                    y: point.y + dy,
                    z: point.z + dz,
                },
                Some(cell.clone()),
            )
        }));
        changes
    }

    /// Per-cell preview data for the in-flight move: the origin area
    /// flashes its current content against the cleared state while the
    /// destination flashes what is under it against the incoming content —
    /// the same two-phase pair the stamp paste preview shows.
    pub fn preview_cells(&self, canvas: &Canvas) -> Vec<LassoPreviewCell> {
        let (dx, dy, dz) = self.world_offset();
        let cleared = PaintedCell {
            facing: CellFacing::PosZ,
            graphic: CellGraphic::Glyph(' '),
            color: PaintColor::flat_rgb(0, 0, 0),
            weight_index: 3,
            shader_stack: Vec::new(),
        };
        let mut previews: Vec<_> = self
            .origin_points
            .iter()
            .map(|point| LassoPreviewCell {
                point: *point,
                current: canvas.get(point).cloned(),
                upcoming: cleared.clone(),
            })
            .collect();
        previews.extend(self.content.iter().map(|(point, cell)| {
            let destination = CellPoint {
                x: point.x + dx,
                y: point.y + dy,
                z: point.z + dz,
            };
            LassoPreviewCell {
                point: destination,
                current: canvas.get(&destination).cloned(),
                upcoming: cell.clone(),
            }
        }));
        previews
    }
}

/// Everything the pointer lifecycle needs from the live session. The
/// entrypoint assembles it per event; the seams here never touch screen
/// space or modules.
pub struct CanvasPointerContext<'a> {
    pub tool_state: &'a RefCell<ToolState>,
    pub selection: &'a Rc<RefCell<PainterSelection>>,
    pub canvas: &'a mut Canvas,
    pub document: &'a mut SharedDocumentRuntime,
    pub document_paths: &'a SharedDocumentPaths,
    pub action_counter: &'a mut u64,
    pub session_user_id: &'a str,
    pub active_layer_id: &'a mut String,
    /// Session-persistence gate: false in session-client mode, where the host
    /// owns saves and this machine's disk log diverged at join time. Disk-
    /// touching commits (snapshot saves, log appends) skip their write half;
    /// runtime mutations and peer publishes stay live.
    pub persist_to_disk: bool,
    /// The host's shape-fade resolver, injected into interpolation-aware
    /// sampling (the picker's blended size pick). `None` keeps the halfway
    /// cutoff.
    pub graphic_fade: Option<&'a ShapeFade>,
    /// Shared typeface-local direct-canvas Detailer state; document writes
    /// stay in this canvas-owner seam and are consumed only on pointer release.
    pub detailer_session: Option<&'a Rc<RefCell<DetailerSession>>>,
}

/// What a text-tool press hands back to the entrypoint: the typing session
/// to install and the stroke start its commits will diff against.
pub struct TypingSessionBegin {
    pub entry: TextEntryState,
    pub stroke_start: StrokeStart,
}

/// Decides one cell's detailer stroke seed: an authored, non-blank cell
/// seeds from its own glyph's typeface tile at its own weight; an empty
/// cell (absent or authored blank) seeds a blank tile at the acting hand's
/// weight, additively only — subtract has nothing to erase there. Shared by
/// the press and by every cell the drag crosses mid-stroke.
fn detailer_seed_for_position(
    ctx: &CanvasPointerContext<'_>,
    position: CellPoint,
    hand: PaintHand,
    mode: DetailerMode,
) -> Option<(
    thaum_renderer_domain::CellWeight,
    thaum_renderer_domain::GlyphTileRaster,
    Option<char>,
)> {
    let Some(fade) = ctx.graphic_fade else {
        return None;
    };
    if let Some(cell) = ctx.canvas.get(&position) {
        if !brush::is_blank_cell(cell) {
            let CellGraphic::Glyph(glyph) = cell.graphic else {
                return None;
            };
            let weight =
                thaum_renderer_domain::CellWeight::from_index_clamped(cell.weight_index as i32);
            let Some(seed) = fade.glyph_tile_at_weight(glyph, weight) else {
                return None;
            };
            return Some((weight, seed, Some(glyph)));
        }
    }
    if mode != DetailerMode::Additive {
        return None;
    }
    let weight = thaum_renderer_domain::CellWeight::from_index_clamped(
        ctx.tool_state.borrow().hand_state(hand).weight_index as i32,
    );
    let Some(seed) = fade.blank_tile_at_weight(weight) else {
        return None;
    };
    Some((weight, seed, None))
}

/// Whether one hand's detailer strokes may resolve across every declared
/// render weight: the multi-weight toggle AND the weight channel unlocked.
/// A locked weight channel forces the resolve to stay scoped to the cell's
/// own weight (J 2026-11-09: "weight lock forces the weight to stay the
/// same as the cell and keeps the other authored changes (character)").
fn detailer_multi_weight_for_hand(ctx: &CanvasPointerContext<'_>, hand: PaintHand) -> bool {
    let state = ctx.tool_state.borrow();
    let hand_state = state.hand_state(hand);
    hand_state.detailer_multi_weight && hand_state.edit_channels.weight
}

/// Detailer's additive color resolve (J 2026-12-06): blends the cell's
/// existing color toward the acting hand's color by
/// `stroke.color_blend_ratio()` — the fraction of the cell's own
/// pre-existing ink this stroke re-touched, never a flat 50%. Subtractive
/// strokes and a locked color channel never touch color at all (`None`,
/// meaning "leave color exactly as the graphic-only commit already does").
/// A cell with no prior raster at all also returns `None`: the existing
/// fresh-authored-cell path already writes the hand's color at 100% for
/// that case, which is what a `1.0` ratio would produce anyway. Shared by
/// every call site that builds a `DetailerStroke`/`DetailerSession` resolve
/// closure, so the live preview and the final commit are always the exact
/// same compute, never two parallel implementations.
fn resolve_detailer_additive_color(
    ctx: &CanvasPointerContext<'_>,
    stroke: &DetailerStroke,
) -> Option<[u8; 3]> {
    if stroke.mode != DetailerMode::Additive {
        return None;
    }
    let old_cell = ctx.canvas.get(&stroke.position)?;
    let tool_state = ctx.tool_state.borrow();
    let hand_state = tool_state.hand_state(stroke.hand);
    if !hand_state.edit_channels.color {
        return None;
    }
    let (old_r, old_g, old_b) = old_cell.color.preview_rgb();
    let (new_r, new_g, new_b) = hand_state.color.preview_rgb();
    let ratio = stroke.color_blend_ratio();
    // A stroke that only adds into previously blank subcells has no old ink
    // coverage to replace, so preserve the authored color representation
    // exactly (including materials/slots) rather than rewriting an equal RGB
    // approximation as FlatRgb.
    if ratio == 0.0 {
        return None;
    }
    let blended = [
        lerp_channel(old_r, new_r, ratio),
        lerp_channel(old_g, new_g, ratio),
        lerp_channel(old_b, new_b, ratio),
    ];
    let resolved = if hand_state.detailer_indexed_color {
        nearest_indexed_rgb(blended, &tool_state.file_palette)
    } else {
        blended
    };
    // A saturated re-touch in the same resolved color is a true no-op; do
    // not manufacture a color-only commit just because it touched old ink.
    (resolved != [old_r, old_g, old_b]).then_some(resolved)
}

/// The single Detailer candidate path used by both live preview and release.
/// Saturated additive re-touches may change only color: keep their authored
/// glyph/weight, but resolve/commit the coverage-ratio color. A stroke that
/// has neither a graphic nor color change remains absent.
fn resolve_detailer_candidate(
    ctx: &CanvasPointerContext<'_>,
    fade: &ShapeFade,
    stroke: &DetailerStroke,
) -> Option<(char, thaum_renderer_domain::CellWeight, Option<[u8; 3]>)> {
    let color = resolve_detailer_additive_color(ctx, stroke);
    if !stroke.visibly_changed() && color.is_none() {
        return None;
    }
    let (glyph, weight) = stroke.resolve(fade)?;
    Some((glyph, weight, color))
}

/// What one vector-construction press grabbed: the drag phases route off
/// this, and release clears it (J 2026-11-09's precedence chart — point >
/// handle > create/close).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VectorPress {
    /// A press on an existing point: a follow-up drag rigid-moves it.
    Point { last: CellPoint },
    /// A press on the selected point's own handle: a follow-up drag moves
    /// that one handle asymmetrically.
    Handle { end: HandleEnd, last: CellPoint },
    /// A press on empty space placed a point: a follow-up drag shapes its
    /// mirrored handles; release leaves the point placed (a click stays a
    /// hard corner).
    Create,
    /// A press that closed the active subpath: no drag follows.
    Closed,
}

/// One hand's open vector construction session. The construction stays open
/// across many presses; Enter, Escape, or equipping a different tool commits
/// the whole session as one action (J 2026-11-09) — release never does.
pub struct VectorPointerSession {
    pub hand: PaintHand,
    pub construction: VectorConstruction,
    press: Option<VectorPress>,
    /// The just-placed empty-space press, kept so the pair's second click
    /// can undo it and start the independent subpath instead (J 2026-11-09:
    /// the double-click intent replaces the first click's placement). The
    /// placed point sits at the pair's cell, so the second click routes
    /// through the point-hit branch — this record is what tells those apart.
    pending_empty_placement: Option<PendingEmptyPlacement>,
}

/// One empty-space placement awaiting its pair's second click: where it
/// landed, what to undo (the whole subpath when the placement started one —
/// a branch's root duplicate goes with it), and the selection to restore.
struct PendingEmptyPlacement {
    cell: CellPoint,
    subpath: usize,
    point: usize,
    whole_subpath: bool,
    previous_selection: Option<VectorSelection>,
}

impl VectorPointerSession {
    fn new(hand: PaintHand) -> Self {
        Self {
            hand,
            construction: VectorConstruction::new(hand),
            press: None,
            pending_empty_placement: None,
        }
    }
}

/// The in-progress pointer strokes across both hands.
pub struct CanvasPointerStrokes {
    lasso: Option<LassoStroke>,
    selection: Option<SelectionStroke>,
    left_image_start: Option<StrokeStart>,
    right_image_start: Option<StrokeStart>,
    left_drag_position: Option<CellPoint>,
    right_drag_position: Option<CellPoint>,
    stamp_hover: Option<StampHover>,
    move_stroke: Option<MoveStroke>,
    vector_move: Option<VectorMoveStroke>,
    /// Each hand's open vector construction session (the vector tool only —
    /// release never commits it; Enter, Escape, or tool-switch does).
    left_vector: Option<VectorPointerSession>,
    right_vector: Option<VectorPointerSession>,
    /// The vector tool's double-click detectors, one for point presses
    /// (toggle handles) and one for empty-cell presses (independent
    /// subpath), both keyed per hand and cell like the move tool's pivot
    /// detector.
    vector_point_click: DoubleClick<(PaintHand, CellPoint)>,
    vector_empty_click: DoubleClick<(PaintHand, CellPoint)>,
    /// The move tool's pivot-set detector: two presses on the same cell within
    /// the shared double-click window pin the active layer's fixed origin.
    move_origin_click: DoubleClick<(PaintHand, CellPoint)>,
    /// The just-set pivot, held for the one-second flash window the entrypoint
    /// renders through the selection's vivid flash shader pair.
    pivot_flash: Option<PivotFlash>,
}

/// How long the pivot-set flash renders after a double-click pin.
const PIVOT_FLASH_DURATION: std::time::Duration = std::time::Duration::from_secs(1);

struct PivotFlash {
    pivot: WorldPoint,
    at: Instant,
}

impl Default for CanvasPointerStrokes {
    fn default() -> Self {
        Self::new()
    }
}

impl CanvasPointerStrokes {
    pub fn new() -> Self {
        Self {
            lasso: None,
            selection: None,
            left_image_start: None,
            right_image_start: None,
            left_drag_position: None,
            right_drag_position: None,
            stamp_hover: None,
            move_stroke: None,
            vector_move: None,
            left_vector: None,
            right_vector: None,
            vector_point_click: DoubleClick::new(),
            vector_empty_click: DoubleClick::new(),
            move_origin_click: DoubleClick::new(),
            pivot_flash: None,
        }
    }

    /// Replaces the live stamp hover (the entrypoint refreshes it every
    /// frame; `None` clears the paste preview). Never affects commits.
    pub fn set_stamp_hover(&mut self, hover: Option<StampHover>) {
        self.stamp_hover = hover;
    }

    /// The in-progress lasso bound, for overlay previews.
    pub fn lasso(&self) -> Option<&LassoStroke> {
        self.lasso.as_ref()
    }

    /// The in-progress selection stroke, for overlay previews.
    pub fn selection(&self) -> Option<&SelectionStroke> {
        self.selection.as_ref()
    }

    /// Whether any hand has an in-progress selection stroke.
    pub fn has_selection_stroke(&self) -> bool {
        self.selection.is_some()
    }

    fn vector_session(&self, hand: PaintHand) -> Option<&VectorPointerSession> {
        match hand {
            PaintHand::Left => self.left_vector.as_ref(),
            PaintHand::Right => self.right_vector.as_ref(),
        }
    }

    fn vector_session_mut(&mut self, hand: PaintHand) -> Option<&mut VectorPointerSession> {
        match hand {
            PaintHand::Left => self.left_vector.as_mut(),
            PaintHand::Right => self.right_vector.as_mut(),
        }
    }

    fn vector_session_mut_or_insert(&mut self, hand: PaintHand) -> &mut VectorPointerSession {
        match hand {
            PaintHand::Left => self
                .left_vector
                .get_or_insert_with(|| VectorPointerSession::new(hand)),
            PaintHand::Right => self
                .right_vector
                .get_or_insert_with(|| VectorPointerSession::new(hand)),
        }
    }

    /// A read-only peek at `hand`'s open vector construction — tests and any
    /// future status readout; only commit mutates through the session take.
    pub fn vector_construction_for(&self, hand: PaintHand) -> Option<&VectorConstruction> {
        self.vector_session(hand)
            .map(|session| &session.construction)
    }

    /// Whether any hand has an open vector construction session — the
    /// entrypoint's signal to intercept Enter/Escape/Backspace/Z before the
    /// ordinary binding dispatch.
    pub fn any_vector_construction_open(&self) -> bool {
        self.left_vector.is_some() || self.right_vector.is_some()
    }

    /// Whether `hand` has an open vector construction session — the
    /// entrypoint's commit-on-tool-switch check (a session commits when its
    /// hand equips a different tool, however the switch arrived: keys,
    /// toolbox clicks, or presets).
    pub fn vector_construction_open_for(&self, hand: PaintHand) -> bool {
        match hand {
            PaintHand::Left => self.left_vector.is_some(),
            PaintHand::Right => self.right_vector.is_some(),
        }
    }

    /// Deletes the selected point of `hand`'s open vector session (the
    /// Backspace/Z gesture, J 2026-11-09). Returns whether a session was
    /// open and consumed the press; deleting the last point cancels the
    /// session without committing — the session's only exit-to-zero path.
    pub fn vector_delete_selected_point(&mut self, hand: PaintHand) -> bool {
        let Some(session) = self.vector_session_mut(hand) else {
            return false;
        };
        session.pending_empty_placement = None;
        let empty = session.construction.delete_selected_point();
        if empty {
            match hand {
                PaintHand::Left => self.left_vector = None,
                PaintHand::Right => self.right_vector = None,
            }
        }
        true
    }

    /// Commits one hand's open vector construction session: fill-then-stroke
    /// authoring through the hand's live stroke/fill sources, staged and
    /// committed as one CellPatchSet record (one undo step). No-op without
    /// an open session. Returns the commit errors.
    pub fn commit_vector_construction_for_hand(
        &mut self,
        ctx: &mut CanvasPointerContext<'_>,
        hand: PaintHand,
        current_breath: u32,
    ) -> Vec<Error> {
        let Some(session) = self.vector_take_session(hand) else {
            return Vec::new();
        };
        let Some(block_id) = ctx
            .document
            .active_raster_block_id(ctx.active_layer_id, current_breath)
        else {
            return Vec::new();
        };
        // One snapshot before the authoring writes: the staged-commit diff
        // below becomes the single committed record.
        let start: StrokeStart = (ctx.canvas.clone(), block_id.clone());
        commit_vector_construction(&ctx.tool_state.borrow(), ctx.canvas, &session.construction);
        let mut errors = Vec::new();
        if let Err(error) = commit_staged_paint_stroke(
            ctx.document,
            ctx.document_paths,
            ctx.action_counter,
            ctx.session_user_id,
            ctx.active_layer_id,
            ctx.canvas,
            Some(start),
            ctx.persist_to_disk,
        ) {
            errors.push(error);
        }
        errors
    }

    fn vector_take_session(&mut self, hand: PaintHand) -> Option<VectorPointerSession> {
        match hand {
            PaintHand::Left => self.left_vector.take(),
            PaintHand::Right => self.right_vector.take(),
        }
    }

    /// Begins one vector-construction press: the interaction chart's
    /// precedence exactly — an existing point first (close precondition,
    /// then double-click toggle, then select), then the selected point's
    /// own handles, then empty space (continue / branch, with the
    /// double-click independent-subpath case). Scoped blocks keep the
    /// session borrow from overlapping the double-click detectors.
    ///
    /// The empty-space double-click pair needs one interception: the pair's
    /// first click already placed a point at its cell, so the second click
    /// routes through the point-hit branch — the pending placement record
    /// (plus the shared double-click window) is what recognizes it as the
    /// pair's completion and undoes the placement first (J 2026-11-09).
    fn begin_vector_press(&mut self, hand: PaintHand, position: CellPoint) {
        let now = Instant::now();
        // Every press notes the empty-pair detector (keyed per hand+cell),
        // so the pair's second click — which routes through the point-hit
        // branch because the first click placed a point there — still lands
        // inside the shared double-click window.
        let empty_double = self.vector_empty_click.note_click((hand, position), now);
        if self
            .vector_session(hand)
            .is_some_and(|session| session.pending_empty_placement.is_some())
        {
            let pending = self
                .vector_session_mut(hand)
                .and_then(|session| session.pending_empty_placement.take());
            if empty_double
                && pending
                    .as_ref()
                    .is_some_and(|pending| pending.cell == position)
            {
                let pending = pending.unwrap();
                let empty = self.vector_session_mut(hand).is_some_and(|session| {
                    session.construction.undo_placement(
                        pending.subpath,
                        pending.point,
                        pending.whole_subpath,
                        pending.previous_selection,
                    )
                });
                if empty {
                    // The placement was the session's only content: the
                    // double-click cancels instead of restarting.
                    match hand {
                        PaintHand::Left => self.left_vector = None,
                        PaintHand::Right => self.right_vector = None,
                    }
                    return;
                }
                let session = self.vector_session_mut_or_insert(hand);
                session.construction.start_independent_subpath(position);
                session.press = None;
                return;
            }
            // Not the pair's completion (wrong cell or beyond the window):
            // the pending record is dropped and the ordinary chart proceeds.
        }
        let point_hit = self
            .vector_session(hand)
            .and_then(|session| session.construction.point_at(position));
        if let Some((subpath, point)) = point_hit {
            // Close precondition first: pressing the active subpath's own
            // first point while its open tail is selected closes.
            let closed = self
                .vector_session_mut(hand)
                .is_some_and(|session| session.construction.try_close_subpath(subpath, position));
            if closed {
                if let Some(session) = self.vector_session_mut(hand) {
                    session.press = Some(VectorPress::Closed);
                }
                return;
            }
            let double = self.vector_point_click.note_click((hand, position), now);
            let session = self.vector_session_mut_or_insert(hand);
            if double {
                // Double-click on an existing point toggles its handles
                // between hard corner and magnitude 1 along the neighbor
                // tangent (J 2026-11-09).
                session.construction.select_point(subpath, point);
                session.construction.toggle_selected_point_handles();
                session.press = None;
            } else {
                session.construction.select_point(subpath, point);
                session.press = Some(VectorPress::Point { last: position });
            }
            return;
        }
        // The selected point's own handles next: only these are ever
        // pressable (nonzero magnitude, distinct cell from the anchor).
        let handle_hit = self
            .vector_session(hand)
            .and_then(|session| session.construction.handle_at(position));
        if let Some(end) = handle_hit {
            let selection = self
                .vector_session(hand)
                .and_then(|session| session.construction.selection());
            if let Some(selection) = selection {
                let session = self.vector_session_mut_or_insert(hand);
                session
                    .construction
                    .select_handle(selection.subpath, selection.point, end);
                session.press = Some(VectorPress::Handle {
                    end,
                    last: position,
                });
            }
            return;
        }
        // Empty space: the press places a point (continue, branch, or fresh
        // per the selection's connection count) and records itself as the
        // pending first click of an empty-space double-click pair — the
        // pair's second click undoes it and starts a brand-new independent
        // subpath at the same cell (J 2026-11-09).
        let previous_selection = self
            .vector_session(hand)
            .and_then(|session| session.construction.selection());
        let subpaths_before = self
            .vector_session(hand)
            .map(|session| session.construction.subpaths().len())
            .unwrap_or(0);
        let session = self.vector_session_mut_or_insert(hand);
        let (subpath, point) = session.construction.place_from_selection(position, None);
        session.pending_empty_placement = Some(PendingEmptyPlacement {
            cell: position,
            subpath,
            point,
            whole_subpath: session.construction.subpaths().len() > subpaths_before,
            previous_selection,
        });
        session.press = Some(VectorPress::Create);
    }

    /// Cancels in-progress work when a press or drag lands on chrome: the
    /// strokes clear regardless of owning hand, the cancelling hand's drag
    /// position clears, staged starts survive (they commit as no-ops). An
    /// open vector session keeps its accumulated construction — only the
    /// transient press drops (a Create press's placed point stays, exactly
    /// like a completed click).
    pub fn cancel(&mut self, hand: PaintHand) {
        self.lasso = None;
        self.selection = None;
        self.move_stroke = None;
        self.vector_move = None;
        if let Some(session) = self.vector_session_mut(hand) {
            session.press = None;
            session.pending_empty_placement = None;
        }
        *self.drag_position_mut(hand) = None;
    }

    /// A button coming up without a release commit just drops the drag trail.
    pub fn clear_drag_position(&mut self, hand: PaintHand) {
        *self.drag_position_mut(hand) = None;
    }

    /// Drops both hands' drag trails (used when neither button is down).
    pub fn clear_drag_positions(&mut self) {
        self.clear_drag_position(PaintHand::Left);
        self.clear_drag_position(PaintHand::Right);
    }

    fn drag_position(&self, hand: PaintHand) -> Option<CellPoint> {
        match hand {
            PaintHand::Left => self.left_drag_position,
            PaintHand::Right => self.right_drag_position,
        }
    }

    fn drag_position_mut(&mut self, hand: PaintHand) -> &mut Option<CellPoint> {
        match hand {
            PaintHand::Left => &mut self.left_drag_position,
            PaintHand::Right => &mut self.right_drag_position,
        }
    }

    fn set_drag_position(&mut self, hand: PaintHand, position: CellPoint) {
        *self.drag_position_mut(hand) = Some(position);
    }

    fn image_start(&self, hand: PaintHand) -> Option<&StrokeStart> {
        match hand {
            PaintHand::Left => self.left_image_start.as_ref(),
            PaintHand::Right => self.right_image_start.as_ref(),
        }
    }

    fn set_image_start(&mut self, hand: PaintHand, start: StrokeStart) {
        match hand {
            PaintHand::Left => self.left_image_start = Some(start),
            PaintHand::Right => self.right_image_start = Some(start),
        }
    }

    /// Dispatches a canvas press for `hand`. Returns a typing session begin
    /// when the text tool started one; every other press begins (or declines
    /// to begin) its stroke internally. A press with no raster block under
    /// the playhead breath begins nothing.
    pub fn begin_press(
        &mut self,
        ctx: &mut CanvasPointerContext<'_>,
        hand: PaintHand,
        position: CellPoint,
        bounds: CanvasBounds,
        orientation: CameraViewOrientation,
        current_breath: u32,
    ) -> Option<TypingSessionBegin> {
        // The press seeds the drag trail so the first drag interpolates a
        // single-cell step from the press cell.
        self.set_drag_position(hand, position);
        // Click-only tools act once on press and never paint or select
        // through strokes; no drag behavior follows. The tool id is hoisted
        // out of the match scrutinee so the short-lived tool_state borrow is
        // gone before the arms borrow_mut (a scrutinee temporary would live
        // through every arm and panic the pick).
        let pressed_tool_id = ctx.tool_state.borrow().tool_for_hand(hand).id();
        if drag_behavior(pressed_tool_id) == DragBehavior::MoveSelection {
            // The move tool never begins a typing session or a selection
            // stroke. Without an active plane selection it is a deliberate
            // no-op stub for the future layer-offset behavior.
            if ctx.tool_state.borrow().hand_state(hand).target == PaintTarget::Image {
                // Double-click with the move tool pins the active layer's
                // fixed pivot to the pressed cell (J 2026-09-12): the pivot
                // is where the feet/head are for multi-cell assets, and the
                // render path relatives cells to it, so re-pivoting never
                // visually moves the layer. The pair's first press may have
                // begun a move stroke, but its release is a zero-delta no-op,
                // so the pivot set is the only effect.
                if self
                    .move_origin_click
                    .note_click((hand, position), Instant::now())
                {
                    // The pivot is a WORLD-fixed point (the anchor content
                    // animates around), but `position` is a content-space
                    // canvas cell — the pointer path already subtracts the
                    // layer's active move offset so clicks land on the right
                    // content. Add the resolved move offset back so the pivot
                    // lands exactly where the user clicked, on a moved layer
                    // or not (J 2026-09-12 bug: with move != 0 the placed
                    // axis was offset wrong by exactly the move offset).
                    let move_offset = ctx
                        .document
                        .move_offset_for_layer(ctx.active_layer_id, current_breath);
                    let pivot = WorldPoint {
                        x: position.x + move_offset.x,
                        y: position.y + move_offset.y,
                        z: position.z + move_offset.z,
                    };
                    commit_layer_origin(
                        ctx.document,
                        ctx.document_paths,
                        ctx.active_layer_id,
                        pivot,
                        ctx.persist_to_disk,
                    );
                    self.pivot_flash = Some(PivotFlash {
                        pivot,
                        at: Instant::now(),
                    });
                    return None;
                }
                let origin_points: Vec<CellPoint> = {
                    let selection = ctx.selection.borrow();
                    if selection.plane().has_selection() {
                        selection.plane().iter().collect()
                    } else {
                        Vec::new()
                    }
                };
                if !origin_points.is_empty() {
                    let content: Vec<(CellPoint, PaintedCell)> = origin_points
                        .iter()
                        .filter_map(|point| {
                            let cell = ctx.canvas.get(point).cloned()?;
                            if brush::is_blank_cell(&cell) {
                                return None;
                            }
                            Some((*point, cell))
                        })
                        .collect();
                    self.move_stroke = Some(MoveStroke::new(
                        hand,
                        position,
                        origin_points,
                        content,
                        orientation,
                    ));
                } else {
                    // No selection: the vector move. The drag offsets the
                    // active layer's render position through its move
                    // property block — raster data stays untouched.
                    self.vector_move = Some(VectorMoveStroke::new(hand, position, orientation));
                }
            }
            return None;
        }
        if drag_behavior(pressed_tool_id) == DragBehavior::ClickOnly {
            match pressed_tool_id {
                // The picker samples the cells under the picking hand's
                // brush-tip footprint into hand state. Its Detail row selects
                // the active layer or the resolved visible-layer composite;
                // the latter makes later visible layers win exactly as they
                // do in the rendered view, without changing the edit layer.
                "picker" => {
                    let (footprint, picker_detail) = {
                        let tool_state = ctx.tool_state.borrow();
                        let hand_state = tool_state.hand_state(hand);
                        (
                            brush::brush_points(position, hand_state.brush_size, orientation),
                            hand_state.picker_detail,
                        )
                    };
                    let composite = picker_detail.then(|| {
                        ctx.document
                            .composited_canvas_in_layer_order(current_breath, ctx.graphic_fade)
                    });
                    let (sampling_position, sampling_footprint) = if picker_detail {
                        // Pointer positions arrive in the active layer's local
                        // space, but the flattened canvas is in render/world
                        // space so it can honor every visible layer's move.
                        let active_move = ctx
                            .document
                            .move_offset_for_layer(ctx.active_layer_id, current_breath);
                        let shift = |point: CellPoint| CellPoint {
                            x: point.x + active_move.x,
                            y: point.y + active_move.y,
                            z: point.z + active_move.z,
                        };
                        (
                            shift(position),
                            footprint.iter().copied().map(shift).collect(),
                        )
                    } else {
                        (position, footprint)
                    };
                    let sampling_canvas = composite.as_ref().unwrap_or(ctx.canvas);
                    ctx.tool_state.borrow_mut().pick_at_for_hand(
                        sampling_canvas,
                        sampling_position,
                        hand,
                        &sampling_footprint,
                        ctx.graphic_fade,
                    );
                }
                // The stamp places the hover preview's payload at the press
                // cell: changes stage once so release commits one undo step.
                "detailer" => {
                    // Detailer is graphic-only and image-only. A press on an
                    // authored glyph seeds its typeface/weight-matched direct
                    // canvas stroke. An empty cell (absent or authored blank)
                    // seeds an empty buffer for additive editing only (J: add
                    // on an empty cell must be able to produce a valid glyph);
                    // subtract has nothing to erase there. Pointer movement
                    // inside and across cells edits each crossed cell's
                    // comparison tile through `paint_detailer_at_cell_local`.
                    let (target, mode) = {
                        let state = ctx.tool_state.borrow();
                        let hand_state = state.hand_state(hand);
                        (hand_state.target, hand_state.detailer_mode)
                    };
                    let Some(session) = ctx.detailer_session else {
                        return None;
                    };
                    if target != PaintTarget::Image {
                        return None;
                    }
                    let Some(fade) = ctx.graphic_fade else {
                        return None;
                    };
                    let Some((weight, seed, seed_glyph)) =
                        detailer_seed_for_position(ctx, position, hand, mode)
                    else {
                        return None;
                    };
                    session.borrow_mut().begin(
                        DetailerStroke::begin(
                            hand,
                            position,
                            mode,
                            weight,
                            detailer_multi_weight_for_hand(ctx, hand),
                            seed,
                            seed_glyph,
                        ),
                        |stroke| resolve_detailer_candidate(ctx, fade, stroke),
                    );
                }
                "stamp" => {
                    let data = self
                        .stamp_hover
                        .as_ref()
                        .filter(|hover| hover.hand == hand)
                        .map(|hover| hover.data.clone());
                    if let Some(data) = data {
                        let block_id = ctx
                            .document
                            .active_raster_block_id(ctx.active_layer_id, current_breath)?;
                        let changes: Vec<(CellPoint, Option<PaintedCell>)> = {
                            let tool_state = ctx.tool_state.borrow();
                            let selection = ctx.selection.borrow();
                            tool_state.stamp_changes_for_hand(
                                ctx.canvas, &selection, &data, position, hand,
                            )
                        }
                        .into_iter()
                        .map(|(point, cell)| (point, Some(cell)))
                        .collect();
                        self.set_image_start(hand, (ctx.canvas.clone(), block_id.clone()));
                        stage_painted_cells_chunk(
                            ctx.document,
                            ctx.canvas,
                            changes,
                            ctx.active_layer_id,
                            &block_id,
                        );
                    }
                }
                _ => {}
            }
            return None;
        }
        // Vector construction: a press begins (or continues) a multi-press
        // session that stays open across many presses — release never
        // commits it; Enter, Escape, or switching tools does (J 2026-11-09).
        if drag_behavior(pressed_tool_id) == DragBehavior::VectorConstruction
            && ctx.tool_state.borrow().hand_state(hand).target == PaintTarget::Image
        {
            self.begin_vector_press(hand, position);
            return None;
        }
        let target = ctx.tool_state.borrow().hand_state(hand).target;
        match target {
            PaintTarget::Selection => {
                if drag_behavior(ctx.tool_state.borrow().tool_for_hand(hand).id())
                    == DragBehavior::ReleaseBound
                {
                    // The bound records only; the enclosed region selects on release.
                    self.lasso = Some(LassoStroke::new(hand, position));
                    None
                } else {
                    let mode = selection_behavior(ctx.tool_state.borrow().tool_for_hand(hand).id())
                        .resolve(ctx.selection.borrow().mode(), SelectionMode::Subtract);
                    let mut stroke = SelectionStroke::new(hand, mode);
                    let points = ctx.tool_state.borrow().selection_points_for_hand(
                        ctx.canvas,
                        position,
                        hand,
                        bounds,
                        orientation,
                    );
                    stroke.extend(points);
                    self.selection = Some(stroke);
                    None
                }
            }
            PaintTarget::Image => {
                if drag_behavior(ctx.tool_state.borrow().tool_for_hand(hand).id())
                    == DragBehavior::TypingSession
                {
                    // Typing-session tools: a click begins a typing session
                    // anchored at the click cell with the hand's brush
                    // captured; typing then owns the keyboard until Escape/exit.
                    let block_id = ctx
                        .document
                        .active_raster_block_id(ctx.active_layer_id, current_breath)?;
                    let brush_cell = ctx.tool_state.borrow().text_brush_cell_for_hand(hand);
                    let (options, space_replace) = {
                        let tool_state = ctx.tool_state.borrow();
                        (tool_state.text_options, tool_state.text_space_replace)
                    };
                    return Some(TypingSessionBegin {
                        entry: TextEntryState::begin(
                            position,
                            orientation,
                            options,
                            space_replace,
                            brush_cell,
                        ),
                        stroke_start: (ctx.canvas.clone(), block_id),
                    });
                }
                let block_id = ctx
                    .document
                    .active_raster_block_id(ctx.active_layer_id, current_breath)?;
                if drag_behavior(ctx.tool_state.borrow().tool_for_hand(hand).id())
                    == DragBehavior::ReleaseBound
                {
                    // The bound records only; the fill lands on release as one
                    // committed stroke.
                    self.set_image_start(hand, (ctx.canvas.clone(), block_id));
                    self.lasso = Some(LassoStroke::new(hand, position));
                    return None;
                }
                self.set_image_start(hand, (ctx.canvas.clone(), block_id.clone()));
                let mut selection_state = ctx.selection.borrow_mut();
                stage_image_edit_chunk(
                    ctx.document,
                    ctx.canvas,
                    &mut ctx.tool_state.borrow_mut(),
                    &mut selection_state,
                    [position],
                    hand,
                    bounds,
                    orientation,
                    ctx.active_layer_id,
                    &block_id,
                );
                None
            }
        }
    }

    /// Folds the release frame into an in-progress move stroke: a focus-depth
    /// scroll or view rotation after the last drag frame must still land. The
    /// entrypoint gates the position with its usual canvas eligibility and
    /// passes only on-canvas release points.
    pub fn fold_move_release(
        &mut self,
        hand: PaintHand,
        position: CellPoint,
        orientation: CameraViewOrientation,
    ) {
        if let Some(stroke) = self.move_stroke.as_mut() {
            if stroke.hand == hand {
                stroke.drag_to(position, orientation);
                return;
            }
        }
        if let Some(stroke) = self.vector_move.as_mut() {
            if stroke.hand == hand {
                stroke.drag_to(position, orientation);
            }
        }
    }

    /// The pending render shift of the in-flight vector move(s): the live
    /// WYSIWYG preview the entrypoint folds into the layer render path. The
    /// raster selection move previews through its own flash overlay instead.
    pub fn pending_move_offset(&self) -> Option<WorldPoint> {
        let mut total = WorldPoint::origin();
        let mut any = false;
        for stroke in self.vector_move.iter() {
            let (dx, dy, dz) = stroke.world_offset();
            total = WorldPoint {
                x: total.x + dx,
                y: total.y + dy,
                z: total.z + dz,
            };
            any = true;
        }
        any.then_some(total)
    }

    /// The pivot to flash, if a double-click pin is still inside its one-second
    /// window. Expired flashes clear here, so the entrypoint can call this
    /// every frame and the flash simply stops rendering after the window.
    pub fn active_pivot_flash(&mut self) -> Option<WorldPoint> {
        let expired = self
            .pivot_flash
            .as_ref()
            .is_some_and(|flash| flash.at.elapsed() >= PIVOT_FLASH_DURATION);
        if expired {
            self.pivot_flash = None;
        }
        self.pivot_flash.as_ref().map(|flash| flash.pivot)
    }

    /// The pending pivot flash without expiry bookkeeping (test seam).
    #[cfg(test)]
    fn pending_pivot_flash(&self) -> Option<WorldPoint> {
        self.pivot_flash.as_ref().map(|flash| flash.pivot)
    }

    /// Test/backward-compatible PosZ-view Detailer sampler. Runtime callers
    /// must use [`Self::paint_detailer_at_cell_local_in_view`] so the stamp
    /// follows the user's current camera right/up axes.
    pub fn paint_detailer_at_cell_local(
        &mut self,
        ctx: &mut CanvasPointerContext<'_>,
        hand: PaintHand,
        position: CellPoint,
        cell_local: [f32; 2],
        brush_size: i32,
    ) {
        self.paint_detailer_at_cell_local_in_view(
            ctx,
            hand,
            position,
            cell_local,
            brush_size,
            CameraViewOrientation {
                depth: thaum_renderer_domain::GlobalDirection::South,
                right: thaum_renderer_domain::GlobalDirection::East,
                up: thaum_renderer_domain::GlobalDirection::Top,
            },
        );
    }

    /// Applies one direct-canvas Detailer sample in the current view plane.
    /// The brush's horizontal/vertical subcell axes follow camera `right` and
    /// screen-down (`-up`), not hard-coded world X/Y. Detailer still authors
    /// ordinary glyphs, but a large multi-cell stamp now draws in the user's
    /// perspective at the time of the stroke.
    pub fn paint_detailer_at_cell_local_in_view(
        &mut self,
        ctx: &mut CanvasPointerContext<'_>,
        hand: PaintHand,
        position: CellPoint,
        cell_local: [f32; 2],
        brush_size: i32,
        orientation: CameraViewOrientation,
    ) {
        let Some(session) = ctx.detailer_session else {
            return;
        };
        let Some(fade) = ctx.graphic_fade else {
            return;
        };
        if session.borrow().active_hand() != Some(hand) {
            return;
        }
        if !session.borrow().has_stroke_at(&position) {
            // The drag crossed into a fresh cell: seed it with the mode the
            // stroke captured at press, under the same guards as a press.
            if !self.seed_detailer_cell(ctx, session, fade, hand, position) {
                return;
            }
        }
        // The typeface tile dimensions are shared by every cell's buffer;
        // read them from the pointer cell's live stroke and decompose the
        // anchored footprint across the cells it touches.
        let (buffer_width, buffer_height) = match session.borrow().stroke_dimensions_at(&position) {
            Some(dimensions) => dimensions,
            None => return,
        };
        let view_position = project_world_relative_to_view(
            orientation,
            WorldPoint::origin(),
            WorldPoint {
                x: position.x,
                y: position.y,
                z: position.z,
            },
        );
        let pointer_x = (view_position.right as f32
            + cell_local[0].clamp(0.0, 1.0 - f32::EPSILON))
            * buffer_width as f32;
        // Glyph tiles run top-to-bottom, whereas view `up` rises on screen.
        let pointer_y = (-view_position.up as f32
            + cell_local[1].clamp(0.0, 1.0 - f32::EPSILON))
            * buffer_height as f32;
        let start_x = DetailerStroke::footprint_start(pointer_x, brush_size);
        let start_y = DetailerStroke::footprint_start(pointer_y, brush_size);
        // Decompose across every cell the actual round footprint reaches.
        // This must use the same extensible bound as `paint_footprint`;
        // clamping here to the legacy 5px range stranded the rest of a large
        // brush inside the pointer cell as a clipped, arbitrary glyph shape.
        let size = brush_size.clamp(1, crate::tool_state::MAX_BRUSH_SIZE) as i64;
        let cell_x_min = start_x.div_euclid(buffer_width as i64);
        let cell_x_max = (start_x + size - 1).div_euclid(buffer_width as i64);
        let cell_y_min = start_y.div_euclid(buffer_height as i64);
        let cell_y_max = (start_y + size - 1).div_euclid(buffer_height as i64);
        let mut samples = Vec::new();
        for cell_y in cell_y_min..=cell_y_max {
            for cell_x in cell_x_min..=cell_x_max {
                let world = unproject_view_relative_to_world(
                    orientation,
                    WorldPoint::origin(),
                    ViewRelativePoint {
                        right: cell_x as i32,
                        up: -(cell_y as i32),
                        depth: view_position.depth,
                    },
                );
                let cell = CellPoint {
                    x: world.x,
                    y: world.y,
                    z: world.z,
                };
                if !session.borrow().has_stroke_at(&cell)
                    && !self.seed_detailer_cell(ctx, session, fade, hand, cell)
                {
                    continue;
                }
                samples.push((
                    cell,
                    start_x - cell_x * buffer_width as i64,
                    start_y - cell_y * buffer_height as i64,
                ));
            }
        }
        session
            .borrow_mut()
            .paint_samples(samples, brush_size, u8::MAX, |stroke| {
                resolve_detailer_candidate(ctx, fade, stroke)
            });
    }

    /// Seeds one cell's detailer stroke under the press guards: image target,
    /// stroke-captured add/erase mode, and the position's own seed rules.
    /// Returns false when the cell cannot participate (wrong target, no fade,
    /// no seedable tile).
    fn seed_detailer_cell(
        &self,
        ctx: &mut CanvasPointerContext<'_>,
        session: &Rc<RefCell<DetailerSession>>,
        fade: &ShapeFade,
        hand: PaintHand,
        position: CellPoint,
    ) -> bool {
        let target_ok = ctx.tool_state.borrow().hand_state(hand).target == PaintTarget::Image;
        let mode = session
            .borrow()
            .stroke_mode()
            .unwrap_or_else(|| ctx.tool_state.borrow().hand_state(hand).detailer_mode);
        if !target_ok {
            return false;
        }
        let Some((weight, seed, seed_glyph)) =
            detailer_seed_for_position(ctx, position, hand, mode)
        else {
            return false;
        };
        session.borrow_mut().begin(
            DetailerStroke::begin(
                hand,
                position,
                mode,
                weight,
                detailer_multi_weight_for_hand(ctx, hand),
                seed,
                seed_glyph,
            ),
            |stroke| resolve_detailer_candidate(ctx, fade, stroke),
        );
        true
    }

    /// Cancels only the hand that lost direct canvas ownership to chrome.
    /// A cancelled Detailer stroke never becomes a release commit.
    pub fn cancel_detailer_for_hand(
        &mut self,
        ctx: &mut CanvasPointerContext<'_>,
        hand: PaintHand,
    ) {
        let Some(session) = ctx.detailer_session else {
            return;
        };
        if session.borrow().active_hand() == Some(hand) {
            session.borrow_mut().cancel();
        }
    }

    /// Ends only the released hand's direct-canvas Detailer stroke. The
    /// normal release path below consumes its queued graphic-only commit.
    pub fn finish_detailer_for_hand(
        &mut self,
        ctx: &mut CanvasPointerContext<'_>,
        hand: PaintHand,
    ) {
        if let Some(session) = ctx.detailer_session {
            session.borrow_mut().finish_for_hand(hand);
        }
    }

    /// Continues the in-progress stroke for `hand` with a canvas drag.
    /// Strokes ignore drags from the other hand; with no stroke in progress,
    /// image-target drags stage chunks and selection-target drags apply per
    /// position. Click-only tools (picker, stamp) never follow drags.
    pub fn continue_drag(
        &mut self,
        ctx: &mut CanvasPointerContext<'_>,
        hand: PaintHand,
        position: CellPoint,
        bounds: CanvasBounds,
        orientation: CameraViewOrientation,
    ) {
        if drag_behavior(ctx.tool_state.borrow().tool_for_hand(hand).id())
            == DragBehavior::MoveSelection
        {
            // The move strokes fold each frame into their view-space
            // offsets; the raster overlay previews the placement while the
            // vector one previews through the live render shift, and release
            // commits the whole move.
            if let Some(stroke) = self.move_stroke.as_mut() {
                if stroke.hand == hand {
                    stroke.drag_to(position, orientation);
                }
            } else if let Some(stroke) = self.vector_move.as_mut() {
                if stroke.hand == hand {
                    stroke.drag_to(position, orientation);
                }
            }
            return;
        }
        if drag_behavior(ctx.tool_state.borrow().tool_for_hand(hand).id())
            == DragBehavior::ClickOnly
        {
            return;
        }
        // Vector construction drags: rigid point moves, asymmetric handle
        // moves, or mirrored-handle shaping on the just-placed point (J
        // 2026-11-09's chart). The drag frame recomputes from the last drag
        // position, so a mid-drag depth scroll folds in like the move tool's.
        if drag_behavior(ctx.tool_state.borrow().tool_for_hand(hand).id())
            == DragBehavior::VectorConstruction
        {
            if let Some(session) = self.vector_session_mut(hand) {
                match session.press {
                    Some(VectorPress::Point { last }) => {
                        let delta = CellPoint {
                            x: position.x - last.x,
                            y: position.y - last.y,
                            z: position.z - last.z,
                        };
                        let selection = session.construction.selection();
                        if let Some(selection) = selection {
                            session.construction.translate_point(
                                selection.subpath,
                                selection.point,
                                delta,
                            );
                        }
                        session.press = Some(VectorPress::Point { last: position });
                    }
                    Some(VectorPress::Handle { end, last }) => {
                        let delta = CellPoint {
                            x: position.x - last.x,
                            y: position.y - last.y,
                            z: position.z - last.z,
                        };
                        let selection = session.construction.selection();
                        if let Some(selection) = selection {
                            session.construction.translate_handle(
                                selection.subpath,
                                selection.point,
                                end,
                                delta,
                            );
                        }
                        session.press = Some(VectorPress::Handle {
                            end,
                            last: position,
                        });
                    }
                    Some(VectorPress::Create) => {
                        // The drag shapes the just-placed point's handles
                        // mirrored around its anchor (authoring-time only).
                        if let Some(anchor) = session
                            .construction
                            .selected_point()
                            .map(|point| point.anchor)
                        {
                            session.construction.mirror_selected_handles_to(CellPoint {
                                x: position.x - anchor.x,
                                y: position.y - anchor.y,
                                z: position.z - anchor.z,
                            });
                        }
                    }
                    // A closed press and no press at all: no drag follows.
                    _ => {}
                }
            }
            return;
        }
        let stroke_positions = self
            .drag_position(hand)
            .map(|last| interpolate_cell_path(last, position))
            .unwrap_or_else(|| vec![position]);
        if let Some(stroke) = self.lasso.as_mut() {
            if stroke.hand == hand {
                stroke.extend(&stroke_positions);
            }
        } else if let Some(stroke) = self.selection.as_mut() {
            if stroke.hand == hand {
                let tool_state = ctx.tool_state.borrow();
                for anchor in &stroke_positions {
                    stroke.extend(tool_state.selection_points_for_hand(
                        ctx.canvas,
                        *anchor,
                        hand,
                        bounds,
                        orientation,
                    ));
                }
            }
        } else {
            let target = ctx.tool_state.borrow().hand_state(hand).target;
            if target == PaintTarget::Image {
                if let Some((_, block_id)) = self.image_start(hand) {
                    let block_id = block_id.clone();
                    let mut selection_state = ctx.selection.borrow_mut();
                    stage_image_edit_chunk(
                        ctx.document,
                        ctx.canvas,
                        &mut ctx.tool_state.borrow_mut(),
                        &mut selection_state,
                        stroke_positions,
                        hand,
                        bounds,
                        orientation,
                        ctx.active_layer_id,
                        &block_id,
                    );
                }
            } else {
                let mut selection_state = ctx.selection.borrow_mut();
                for anchor in stroke_positions {
                    ctx.tool_state.borrow_mut().apply_at_for_hand(
                        ctx.canvas,
                        &mut selection_state,
                        anchor,
                        hand,
                        bounds,
                        orientation,
                    );
                }
            }
        }
        self.set_drag_position(hand, position);
    }

    /// Releases a finished selection stroke: the plane points apply to the
    /// selection and mirror into the document channel as an exact
    /// replacement. No-op without a stroke in progress.
    pub fn finish_selection_stroke(
        &mut self,
        ctx: &mut CanvasPointerContext<'_>,
        current_breath: u32,
    ) {
        let Some(stroke) = self.selection.take() else {
            return;
        };
        ctx.selection
            .borrow_mut()
            .apply_plane_points_with_mode(stroke.points, stroke.mode);
        // Mirror the full 3D set into the document channel as an exact
        // replacement — the channel is the shared truth, the plane cache
        // is the interaction surface.
        let points: Vec<CellPoint> = ctx.selection.borrow().plane().iter().collect();
        commit_selection_channel(
            ctx.document,
            ctx.document_paths,
            points,
            SelectionMode::Replace,
            ctx.active_layer_id,
            current_breath,
            ctx.canvas,
            ctx.selection,
            ctx.action_counter,
            ctx.persist_to_disk,
        );
    }

    /// Releases everything else: a closed lasso bound fills or selects its
    /// enclosed region, and each hand's staged stroke commits once (one undo
    /// per stroke). Returns the commit errors so the entrypoint can report
    /// them without the seam owning logging policy.
    pub fn finish_pointer_stroke(
        &mut self,
        ctx: &mut CanvasPointerContext<'_>,
        orientation: CameraViewOrientation,
        current_breath: u32,
        auto_key: bool,
    ) -> Vec<Error> {
        let mut errors = Vec::new();
        // A vector release never commits: the session stays open across
        // presses (Enter/Escape/tool-switch commits). Only the transient
        // press drops.
        if let Some(session) = self.left_vector.as_mut() {
            session.press = None;
        }
        if let Some(session) = self.right_vector.as_mut() {
            session.press = None;
        }
        if let Some(stroke) = self.vector_move.take() {
            let (dx, dy, dz) = stroke.world_offset();
            if let Err(error) = commit_move_offset(
                ctx.document,
                ctx.document_paths,
                ctx.active_layer_id,
                WorldPoint {
                    x: dx,
                    y: dy,
                    z: dz,
                },
                current_breath,
                ctx.persist_to_disk,
                auto_key,
            ) {
                errors.push(error);
            }
        }
        if let Some(stroke) = self.move_stroke.take() {
            if let Some(block_id) = ctx
                .document
                .active_raster_block_id(ctx.active_layer_id, current_breath)
            {
                let start = (ctx.canvas.clone(), block_id.clone());
                stage_painted_cells_chunk(
                    ctx.document,
                    ctx.canvas,
                    stroke.commit_changes(),
                    ctx.active_layer_id,
                    &block_id,
                );
                // One move is one undo step: the staged commit loop below
                // diffs the press snapshot against the moved canvas.
                self.set_image_start(stroke.hand, start);
                // Re-anchor the selection at the moved location as an exact
                // 3D replacement: a mid-drag view rotation can legitimately
                // leave the moved set spanning depths, so this path never
                // plane-filters. The channel mirror is the shared truth, the
                // plane set the interaction surface — the same split a
                // selection stroke commits through.
                let (dx, dy, dz) = stroke.world_offset();
                let translated = stroke.origin_points.iter().map(|point| CellPoint {
                    x: point.x + dx,
                    y: point.y + dy,
                    z: point.z + dz,
                });
                ctx.selection
                    .borrow_mut()
                    .replace_plane_points_exact(translated);
                let points: Vec<CellPoint> = ctx.selection.borrow().plane().iter().collect();
                commit_selection_channel(
                    ctx.document,
                    ctx.document_paths,
                    points,
                    SelectionMode::Replace,
                    ctx.active_layer_id,
                    current_breath,
                    ctx.canvas,
                    ctx.selection,
                    ctx.action_counter,
                    ctx.persist_to_disk,
                );
            }
        }
        if let Some(stroke) = self.lasso.take() {
            let target = ctx.tool_state.borrow().hand_state(stroke.hand).target;
            if target == PaintTarget::Image {
                ctx.tool_state.borrow_mut().apply_lasso_for_hand(
                    ctx.canvas,
                    &ctx.selection.borrow(),
                    &stroke.path,
                    stroke.hand,
                    orientation,
                );
            } else {
                {
                    let mut selection_state = ctx.selection.borrow_mut();
                    let tool_state = ctx.tool_state.borrow();
                    tool_state.apply_lasso_selection_for_hand(
                        ctx.canvas,
                        &mut selection_state,
                        &stroke.path,
                        stroke.hand,
                        orientation,
                    );
                }
                let points: Vec<CellPoint> = ctx.selection.borrow().plane().iter().collect();
                commit_selection_channel(
                    ctx.document,
                    ctx.document_paths,
                    points,
                    SelectionMode::Replace,
                    ctx.active_layer_id,
                    current_breath,
                    ctx.canvas,
                    ctx.selection,
                    ctx.action_counter,
                    ctx.persist_to_disk,
                );
            }
        }
        // The detail grid ends independently from the canvas pointer. Its
        // queued requests are consumed here, where document writes and undo
        // records belong. One multi-cell stroke is one action: every changed
        // cell stages together into a single CellPatchSet record. Each cell
        // clones its authored cell before changing only its graphic,
        // preserving color, weight, shaders, and facing exactly; an empty
        // cell (absent or a legacy authored blank) is authored fresh from the
        // committing hand's color and weight. A resolved blank removes the
        // cell through the shared empty-cell write rule.
        let commits = ctx
            .detailer_session
            .map(|session| session.borrow_mut().take_pending_commits())
            .unwrap_or_default();
        if !commits.is_empty() {
            let mut changes = Vec::with_capacity(commits.len());
            let committing_hand = commits[0].hand;
            for commit in commits {
                // Preserve every authored field the Detailer does not own.
                // Color changes only when its resolved additive blend carries
                // a value; an empty cell is still authored from the acting
                // hand's color and weight.
                let existing = brush::effective_cell(ctx.canvas.get(&commit.position));
                if existing.is_some_and(|cell| {
                    cell.graphic == CellGraphic::Glyph(commit.graphic)
                        && cell.weight_index == commit.weight.as_index() as i64
                        && commit.color.is_none()
                }) {
                    continue;
                }
                let mut cell = match existing.cloned() {
                    Some(cell) => cell,
                    None => {
                        let hand_state = ctx.tool_state.borrow().hand_state(commit.hand);
                        PaintedCell {
                            facing: CellFacing::PosZ,
                            graphic: CellGraphic::Glyph(' '),
                            color: hand_state.color.clone(),
                            weight_index: hand_state.weight_index,
                            shader_stack: Vec::new(),
                        }
                    }
                };
                cell.graphic = CellGraphic::Glyph(commit.graphic);
                // The resolved weight: the cell's own weight when the resolve
                // stayed weight-scoped (a no-op write), or the winning
                // glyph's weight on a cross-weight resolve (J 2026-11-09
                // multi-weight).
                cell.weight_index = commit.weight.as_index() as i64;
                if let Some([red, green, blue]) = commit.color {
                    cell.color = PaintColor::flat_rgb(red, green, blue);
                }
                let change = (!brush::is_blank_cell(&cell)).then_some(cell);
                changes.push((commit.position, change));
            }
            if changes.is_empty() {
                // A resolve that landed back on each cell's own authored
                // glyph writes nothing visible; stage nothing.
            } else if let Some(block_id) = ctx
                .document
                .active_raster_block_id(ctx.active_layer_id, current_breath)
            {
                let start = (ctx.canvas.clone(), block_id.clone());
                stage_painted_cells_chunk(
                    ctx.document,
                    ctx.canvas,
                    changes,
                    ctx.active_layer_id,
                    &block_id,
                );
                self.set_image_start(committing_hand, start);
            }
        }
        for start in [self.left_image_start.take(), self.right_image_start.take()] {
            if let Err(error) = commit_staged_paint_stroke(
                ctx.document,
                ctx.document_paths,
                ctx.action_counter,
                ctx.session_user_id,
                ctx.active_layer_id,
                ctx.canvas,
                start,
                ctx.persist_to_disk,
            ) {
                errors.push(error);
            }
        }
        errors
    }

    /// Overlay groups for in-progress strokes: the plane-selection preview
    /// (with any active selection stroke) and, when a lasso bound is open,
    /// the bound path plus its live interior preview. The image/selection
    /// target dispatch mirrors the release commit's — a preview must show
    /// exactly what release will paint. Never commits anything.
    pub fn overlay_cell_groups(
        &self,
        ctx: &mut CanvasPointerContext<'_>,
        orientation: CameraViewOrientation,
        vivid: CellColor,
    ) -> Vec<CellGroup> {
        let mut groups = build_plane_selection_cell_groups(
            &ctx.selection.borrow(),
            self.selection.as_ref(),
            ctx.canvas,
            vivid,
        );
        // Detailer never mutates the canvas until grid release. Overlay each
        // crossed cell's resolved candidate so the document remains the
        // source of truth while the user compares live changes. The preview
        // cell is the exact cell release would write — the existing cell
        // cloned with only its graphic swapped (color, weight, facing, and
        // shader stack preserved), or a fresh cell from the acting hand's
        // color and weight — and the document pass suppresses the
        // pre-edit cell underneath, so the preview replaces the cell instead
        // of compositing over it (J 2026-11-09: preview must be the same
        // implementation as the final).
        for (position, glyph, weight, color) in ctx
            .detailer_session
            .map(|session| session.borrow().pending_previews())
            .unwrap_or_default()
        {
            let hand = ctx
                .detailer_session
                .and_then(|session| session.borrow().active_hand())
                .unwrap_or(PaintHand::Left);
            let preview_cell = match ctx.canvas.get(&position).cloned() {
                Some(mut painted) => {
                    painted.graphic = CellGraphic::Glyph(glyph);
                    // A cross-weight resolve commits the winning glyph's
                    // weight; the preview shows exactly that.
                    painted.weight_index = weight.as_index() as i64;
                    if let Some([red, green, blue]) = color {
                        painted.color = PaintColor::flat_rgb(red, green, blue);
                    }
                    painted
                }
                None => {
                    let hand_state = ctx.tool_state.borrow().hand_state(hand);
                    PaintedCell {
                        facing: CellFacing::PosZ,
                        graphic: CellGraphic::Glyph(glyph),
                        color: hand_state.color.clone(),
                        weight_index: weight.as_index() as i64,
                        shader_stack: Vec::new(),
                    }
                }
            };
            let mut preview = CellGroup::new(WorldPoint::origin());
            preview.insert(Cell {
                position,
                graphic: preview_cell.graphic.clone(),
                color: preview_cell.color.to_cell_color(),
                weight: thaum_renderer_domain::CellWeight::from_index_clamped(
                    preview_cell.weight_index as i32,
                ),
                facing: preview_cell.facing,
                shader_stack: resolve_painted_shader_stack(&preview_cell.shader_stack),
                ..Cell::default()
            });
            groups.push(preview);
        }
        if let Some(stroke) = &self.lasso {
            groups.push(build_lasso_path_cell_group(stroke));
            let target = ctx.tool_state.borrow().hand_state(stroke.hand).target;
            let previews = if target == PaintTarget::Image {
                ctx.tool_state.borrow().lasso_preview_cells(
                    ctx.canvas,
                    &ctx.selection.borrow(),
                    &stroke.path,
                    stroke.hand,
                    orientation,
                )
            } else {
                // Selection-target lasso: the drawing will not change, so both
                // flash halves show the cell as currently drawn (vivid recolor
                // vs true) — the selection display behavior.
                ctx.tool_state.borrow().lasso_select_preview_cells(
                    ctx.canvas,
                    &stroke.path,
                    stroke.hand,
                    orientation,
                )
            };
            groups.extend(build_lasso_preview_cell_groups(&previews, vivid));
        }
        if let Some(hover) = &self.stamp_hover {
            // Two-phase paste preview: the cells as currently drawn flash
            // against the cells the press will place, through the same
            // resolution the press stages.
            let previews = {
                let tool_state = ctx.tool_state.borrow();
                let selection = ctx.selection.borrow();
                tool_state.stamp_preview_cells(
                    ctx.canvas,
                    &selection,
                    &hover.data,
                    hover.anchor,
                    hover.hand,
                )
            };
            groups.extend(build_lasso_preview_cell_groups(&previews, vivid));
        }
        if let Some(stroke) = &self.move_stroke {
            // Two-phase move preview: the origin area flashes its content
            // against the cleared state while the destination flashes what
            // release will place there.
            let previews = stroke.preview_cells(ctx.canvas);
            groups.extend(build_lasso_preview_cell_groups(&previews, vivid));
        }
        // Open vector construction sessions render both construction guides
        // and the exact fill/stroke cells Enter would author. The latter uses
        // the shared two-phase preview renderer, matching lasso's current vs
        // upcoming flash and the commit's source/channel semantics.
        for session in [&self.left_vector, &self.right_vector]
            .into_iter()
            .flatten()
        {
            groups.extend(build_vector_preview_cell_groups(
                &session.construction,
                vivid,
            ));
            let previews =
                vector_preview_cells(&ctx.tool_state.borrow(), ctx.canvas, &session.construction);
            groups.extend(build_lasso_preview_cell_groups(&previews, vivid));
        }
        groups
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        brush::{apply_brush, PaintedCell},
        document_locations::new_unsaved_document,
        layers_runtime::resolved_active_layer_id,
        paint_color::PaintColor,
        session_document::sync_canvas_from_active_layer,
        tool_state::{PaintChannel, PaintTool},
    };
    use thaum_renderer_domain::{
        camera_view_orientation_for_camera, CameraRoll, CameraSwing, CellColor, CellGraphic,
        CellWeight,
    };

    fn canvas_bounds() -> CanvasBounds {
        CanvasBounds {
            x0: -16,
            y0: -16,
            x1: 16,
            y1: 16,
            z: 0,
            plane_axis: Default::default(),
        }
    }

    fn flat_view() -> CameraViewOrientation {
        camera_view_orientation_for_camera(CameraSwing::PosZ, CameraRoll::Deg0)
    }

    fn point(x: i32, y: i32) -> CellPoint {
        CellPoint { x, y, z: 0 }
    }

    fn point_at(x: i32, y: i32, z: i32) -> CellPoint {
        CellPoint { x, y, z }
    }

    /// A minimal live session: one layer's canvas, tool state, selection, and
    /// a document runtime rooted in a temp dir, mirroring what the entrypoint
    /// wires into the seam.
    struct Session {
        tool_state: RefCell<ToolState>,
        selection: Rc<RefCell<PainterSelection>>,
        canvas: Canvas,
        document: SharedDocumentRuntime,
        document_paths: SharedDocumentPaths,
        action_counter: u64,
        user: String,
        layer_id: String,
    }

    impl Session {
        fn new() -> Self {
            let document = new_unsaved_document();
            let layer_id = resolved_active_layer_id(&document, None);
            let document_paths = SharedDocumentPaths::new(std::env::temp_dir().join(format!(
                "canvas-pointer-test-{}-{}",
                std::process::id(),
                {
                    use std::sync::atomic::{AtomicUsize, Ordering};
                    static SESSION_SEQ: AtomicUsize = AtomicUsize::new(0);
                    SESSION_SEQ.fetch_add(1, Ordering::Relaxed)
                }
            )));
            let mut canvas = Canvas::new();
            sync_canvas_from_active_layer(&document, &layer_id, 0, &mut canvas);
            Self {
                tool_state: RefCell::new(ToolState::default()),
                selection: Rc::new(RefCell::new(PainterSelection::new(canvas_bounds()))),
                canvas,
                document,
                document_paths,
                action_counter: 0,
                user: "test-user".to_string(),
                layer_id,
            }
        }

        fn ctx(&mut self) -> CanvasPointerContext<'_> {
            CanvasPointerContext {
                tool_state: &self.tool_state,
                selection: &self.selection,
                canvas: &mut self.canvas,
                document: &mut self.document,
                document_paths: &self.document_paths,
                action_counter: &mut self.action_counter,
                session_user_id: &self.user,
                active_layer_id: &mut self.layer_id,
                persist_to_disk: true,
                graphic_fade: None,
                detailer_session: None,
            }
        }

        /// A ctx with the live fade and detailer session wired, mirroring the
        /// entrypoint's per-frame context for Detailer interactions.
        fn detailer_ctx<'a>(
            &'a mut self,
            fade: &'a ShapeFade,
            detailer: &'a Rc<RefCell<DetailerSession>>,
        ) -> CanvasPointerContext<'a> {
            let mut ctx = self.ctx();
            ctx.graphic_fade = Some(fade);
            ctx.detailer_session = Some(detailer);
            ctx
        }
    }

    #[test]
    fn lasso_press_drag_release_fills_the_enclosed_region_as_one_commit() {
        let mut session = Session::new();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Lasso);
            tool_state.set_graphic_for_hand(PaintHand::Left, CellGraphic::Glyph('.'));
        }
        // Something drawn inside the bound so the fill visibly changes it.
        apply_brush(
            &mut session.canvas,
            point(1, 1),
            PaintedCell {
                facing: CellFacing::PosZ,
                graphic: CellGraphic::Glyph('#'),
                color: PaintColor::FlatRgb(255, 255, 255),
                weight_index: 1,
                shader_stack: Vec::new(),
            },
        );

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, 0),
            bounds,
            flat_view(),
            0,
        );
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(2, 0),
            bounds,
            flat_view(),
        );
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(2, 2),
            bounds,
            flat_view(),
        );
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, 2),
            bounds,
            flat_view(),
        );
        assert!(strokes.lasso().is_some());

        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());
        assert!(strokes.lasso().is_none());
        // The enclosed cell took the hand's glyph, in exactly one commit.
        let painted = session.canvas.get(&point(1, 1)).unwrap();
        assert_eq!(painted.graphic, CellGraphic::Glyph('.'));
        assert_eq!(session.action_counter, 1);
    }

    /// Regression for multiplayer reports: a cell authored by lasso must
    /// remain a real glyph seed for the Detailer, never degrade into the
    /// blank/clear comparison tile between the lasso commit and the next
    /// tool press.
    #[test]
    fn detailer_seeds_and_edits_a_cell_just_authored_by_lasso() {
        let mut session = Session::new();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Lasso);
            tool_state.set_graphic_for_hand(PaintHand::Left, CellGraphic::Glyph('o'));
        }
        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        for position in [point(0, 0), point(2, 0), point(2, 2), point(0, 2)] {
            if strokes.lasso().is_none() {
                strokes.begin_press(
                    &mut session.ctx(),
                    PaintHand::Left,
                    position,
                    bounds,
                    flat_view(),
                    0,
                );
            } else {
                strokes.continue_drag(
                    &mut session.ctx(),
                    PaintHand::Left,
                    position,
                    bounds,
                    flat_view(),
                );
            }
        }
        assert!(strokes
            .finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false)
            .is_empty());
        assert_eq!(
            session.canvas.get(&point(1, 1)).map(|cell| &cell.graphic),
            Some(&CellGraphic::Glyph('o'))
        );

        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));
        strokes.begin_press(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Left,
            point(1, 1),
            bounds,
            flat_view(),
            0,
        );
        assert!(detailer.borrow().is_active(), "lasso glyph seeded Detailer");
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(1, 1), &CENTER_SWEEP),
        );
        assert_eq!(
            detailer
                .borrow()
                .pending_at(&point(1, 1))
                .map(|(glyph, _, _)| glyph),
            Some('#')
        );
    }

    #[test]
    fn drags_from_the_other_hand_do_not_extend_the_stroke() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Lasso);

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, 0),
            bounds,
            flat_view(),
            0,
        );
        let path_before = strokes.lasso().unwrap().path.clone();
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Right,
            point(5, 5),
            bounds,
            flat_view(),
        );
        assert_eq!(strokes.lasso().unwrap().path, path_before);

        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(2, 0),
            bounds,
            flat_view(),
        );
        assert!(strokes.lasso().unwrap().path.len() > path_before.len());
    }

    #[test]
    fn selection_target_press_begins_a_stroke_and_release_commits_the_channel() {
        let mut session = Session::new();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Brush);
            tool_state.set_target_for_hand(PaintHand::Left, PaintTarget::Selection);
        }

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, 0),
            bounds,
            flat_view(),
            0,
        );
        assert!(strokes.selection().is_some());
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(1, 0),
            bounds,
            flat_view(),
        );
        strokes.finish_selection_stroke(&mut session.ctx(), 0);

        assert!(strokes.selection().is_none());
        let plane_points: Vec<CellPoint> = session.selection.borrow().plane().iter().collect();
        assert!(!plane_points.is_empty());
        // Selection commits mirror into the document channel via snapshot, not
        // as action records — the counter must stay untouched.
        assert_eq!(session.action_counter, 0);
    }

    #[test]
    fn text_press_hands_back_a_typing_session() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Text);

        let mut strokes = CanvasPointerStrokes::new();
        let typing = strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(3, 4),
            canvas_bounds(),
            flat_view(),
            0,
        );
        let typing = typing.expect("text press must begin a typing session");
        assert_eq!(typing.entry.cursor_point(), point(3, 4));
        assert!(typing.entry.pending_changes().is_empty());
        // The stroke start snapshots the canvas and its raster block so the
        // typed segment commits as one record on Escape/exit.
        assert!(!typing.stroke_start.1.is_empty());
    }

    #[test]
    fn overlay_cell_groups_follow_in_progress_strokes() {
        let vivid = CellColor::Flat([1.0, 0.0, 0.0, 1.0]);
        let mut session = Session::new();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Lasso);
            tool_state.set_graphic_for_hand(PaintHand::Left, CellGraphic::Glyph('.'));
        }
        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, 0),
            bounds,
            flat_view(),
            0,
        );
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(2, 2),
            bounds,
            flat_view(),
        );

        // Open lasso bound: the bound path plus its flash-preview groups.
        let groups = strokes.overlay_cell_groups(&mut session.ctx(), flat_view(), vivid);
        assert!(!groups.is_empty());

        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());
        // Nothing in progress and nothing selected: every returned overlay
        // group is an empty shell with no cells.
        let groups = strokes.overlay_cell_groups(&mut session.ctx(), flat_view(), vivid);
        assert!(groups
            .iter()
            .all(|group| group.iter_cells().next().is_none()));
    }

    #[test]
    fn cancel_clears_in_progress_strokes_and_release_stays_a_no_op() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Lasso);

        let mut strokes = CanvasPointerStrokes::new();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, 0),
            canvas_bounds(),
            flat_view(),
            0,
        );
        strokes.cancel(PaintHand::Left);
        assert!(strokes.lasso().is_none());
        assert!(strokes.selection().is_none());

        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());
        assert_eq!(session.action_counter, 0);
    }

    use crate::clipboard::WorldCopyData;
    use std::collections::BTreeMap;

    fn hover_for(hand: PaintHand, anchor: CellPoint) -> StampHover {
        let mut cells = BTreeMap::new();
        cells.insert(
            CellPoint { x: 0, y: 0, z: 0 },
            PaintedCell {
                facing: CellFacing::PosZ,
                graphic: CellGraphic::Glyph('a'),
                color: PaintColor::FlatRgb(255, 255, 255),
                weight_index: 1,
                shader_stack: Vec::new(),
            },
        );
        cells.insert(
            CellPoint { x: 1, y: 0, z: 0 },
            PaintedCell {
                facing: CellFacing::PosZ,
                graphic: CellGraphic::Glyph('b'),
                color: PaintColor::FlatRgb(255, 255, 255),
                weight_index: 1,
                shader_stack: Vec::new(),
            },
        );
        StampHover {
            hand,
            anchor,
            data: WorldCopyData {
                anchor: CellPoint { x: 0, y: 0, z: 0 },
                center: CellPoint { x: 0, y: 0, z: 0 },
                cells,
            },
        }
    }

    #[test]
    fn stamp_press_places_the_copied_cells_as_one_commit_and_ignores_drags() {
        let mut session = Session::new();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Stamp);
            tool_state.set_graphic_for_hand(PaintHand::Left, CellGraphic::Glyph('.'));
        }

        let mut strokes = CanvasPointerStrokes::new();
        strokes.set_stamp_hover(Some(hover_for(PaintHand::Left, point(5, 5))));
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(5, 5),
            bounds,
            flat_view(),
            0,
        );
        // The stamp lands with the copied cells' own appearance, staged
        // not committed yet.
        let painted = session.canvas.get(&point(5, 5)).unwrap();
        assert_eq!(painted.graphic, CellGraphic::Glyph('a'));
        assert!(session.canvas.get(&point(6, 5)).is_some());
        assert_eq!(session.action_counter, 0);

        // Drags never stamp: a click-only tool places exactly once.
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(8, 8),
            bounds,
            flat_view(),
        );
        assert!(session.canvas.get(&point(8, 8)).is_none());
        assert!(session.canvas.get(&point(9, 8)).is_none());

        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());
        assert_eq!(session.action_counter, 1);
    }

    #[test]
    fn stamp_press_without_a_hover_payload_is_a_no_op() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Stamp);

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(5, 5),
            bounds,
            flat_view(),
            0,
        );
        assert!(session.canvas.get(&point(5, 5)).is_none());

        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());
        assert_eq!(session.action_counter, 0);
    }

    #[test]
    fn stamp_hover_for_one_hand_does_not_stamp_from_the_other() {
        let mut session = Session::new();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Stamp);
            tool_state.set_tool_for_hand(PaintHand::Right, PaintTool::Stamp);
        }

        let mut strokes = CanvasPointerStrokes::new();
        strokes.set_stamp_hover(Some(hover_for(PaintHand::Left, point(5, 5))));
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Right,
            point(5, 5),
            bounds,
            flat_view(),
            0,
        );
        assert!(session.canvas.get(&point(5, 5)).is_none());
    }

    #[test]
    fn stamp_hover_builds_a_two_phase_flash_preview() {
        let mut session = Session::new();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Stamp);
            tool_state.set_graphic_for_hand(PaintHand::Left, CellGraphic::Glyph('.'));
        }
        apply_brush(
            &mut session.canvas,
            point(5, 5),
            PaintedCell {
                facing: CellFacing::PosZ,
                graphic: CellGraphic::Glyph('a'),
                color: PaintColor::FlatRgb(255, 255, 255),
                weight_index: 1,
                shader_stack: Vec::new(),
            },
        );

        let mut strokes = CanvasPointerStrokes::new();
        strokes.set_stamp_hover(Some(hover_for(PaintHand::Left, point(5, 5))));
        let groups = strokes.overlay_cell_groups(
            &mut session.ctx(),
            flat_view(),
            CellColor::Flat([0.5, 1.0, 0.75, 1.0]),
        );
        // Two flash phases over the two copied cells.
        let overlay_cells: Vec<_> = groups.iter().flat_map(|group| group.iter_cells()).collect();
        assert_eq!(overlay_cells.len(), 4);
    }

    fn brush_cell(graphic: char) -> PaintedCell {
        PaintedCell {
            facing: CellFacing::PosZ,
            graphic: CellGraphic::Glyph(graphic),
            color: PaintColor::FlatRgb(255, 255, 255),
            weight_index: 1,
            shader_stack: Vec::new(),
        }
    }

    #[test]
    fn move_release_folds_a_depth_scroll_that_followed_the_last_drag_frame() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Move);
        apply_brush(&mut session.canvas, point(1, 1), brush_cell('#'));
        session
            .selection
            .borrow_mut()
            .apply_plane_points_with_mode([point(1, 1)], SelectionMode::Replace);

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, 0),
            bounds,
            flat_view(),
            0,
        );
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(2, 0),
            bounds,
            flat_view(),
        );
        // The user scrolls the focus depth to z=2 and releases without any
        // further pointer motion: the release frame folds the depth delta.
        strokes.fold_move_release(PaintHand::Left, point_at(2, 0, 2), flat_view());
        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());

        assert!(session.canvas.get(&point(1, 1)).is_none());
        assert_eq!(
            session.canvas.get(&point_at(3, 1, 2)).unwrap().graphic,
            CellGraphic::Glyph('#')
        );
    }

    #[test]
    fn move_tool_double_click_pins_the_layer_pivot_without_moving_content() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Move);
        // The layer sits at a non-zero move offset (J 2026-09-12 bug): the
        // pivot is world-fixed, so a click on the moved layer must store the
        // world spot under the cursor — clicked content cell + move offset —
        // not the raw canvas cell, or the placed axis lands offset wrong.
        session
            .document
            .add_move_offset(&session.layer_id, 0, WorldPoint { x: 4, y: -2, z: 0 });
        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();

        // First press on the cell: a plain single click — the vector move
        // stroke starts, releases as a zero-delta no-op, and the pivot stays
        // at the default.
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(3, 2),
            bounds,
            flat_view(),
            0,
        );
        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());
        assert_eq!(
            session.document.layer_origin(&session.layer_id),
            Some(WorldPoint { x: 0, y: 0, z: 0 })
        );

        // Immediate second press on the same cell: the double-click pivot
        // set — no move stroke begins, the pivot lands on the clicked cell
        // PLUS the layer's move offset (world-fixed pivot), and the
        // one-second pivot flash arms at that same world spot.
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(3, 2),
            bounds,
            flat_view(),
            0,
        );
        assert_eq!(
            session.document.layer_origin(&session.layer_id),
            Some(WorldPoint { x: 7, y: 0, z: 0 })
        );
        assert_eq!(
            strokes.pending_pivot_flash(),
            Some(WorldPoint { x: 7, y: 0, z: 0 })
        );
        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());

        // A press on a different cell opens a fresh click window: no pivot
        // change until a matching second click arrives.
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, 0),
            bounds,
            flat_view(),
            0,
        );
        assert_eq!(
            session.document.layer_origin(&session.layer_id),
            Some(WorldPoint { x: 7, y: 0, z: 0 })
        );
    }

    #[test]
    fn move_release_fold_ignores_the_other_hand() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Move);
        apply_brush(&mut session.canvas, point(1, 1), brush_cell('#'));
        session
            .selection
            .borrow_mut()
            .apply_plane_points_with_mode([point(1, 1)], SelectionMode::Replace);

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, 0),
            bounds,
            flat_view(),
            0,
        );
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(2, 0),
            bounds,
            flat_view(),
        );
        // A right-hand release folds nothing into the left hand's move.
        strokes.fold_move_release(PaintHand::Right, point_at(2, 0, 2), flat_view());
        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());

        assert_eq!(
            session.canvas.get(&point(3, 1)).unwrap().graphic,
            CellGraphic::Glyph('#')
        );
    }

    #[test]
    fn move_press_drag_release_moves_the_selected_content_as_one_commit() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Move);
        apply_brush(&mut session.canvas, point(1, 1), brush_cell('#'));
        apply_brush(&mut session.canvas, point(1, 2), brush_cell('a'));
        session
            .selection
            .borrow_mut()
            .apply_plane_points_with_mode([point(1, 1), point(1, 2)], SelectionMode::Replace);

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, 0),
            bounds,
            flat_view(),
            0,
        );
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(3, 1),
            bounds,
            flat_view(),
        );
        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());

        // The origin area is cleared, the content sits at the new place:
        // the drag from (0,0) to (3,1) offsets everything by (+3,+1).
        assert!(session.canvas.get(&point(1, 1)).is_none());
        assert!(session.canvas.get(&point(1, 2)).is_none());
        assert_eq!(
            session.canvas.get(&point(4, 2)).unwrap().graphic,
            CellGraphic::Glyph('#')
        );
        assert_eq!(
            session.canvas.get(&point(4, 3)).unwrap().graphic,
            CellGraphic::Glyph('a')
        );
        // One bounded move, one undo step.
        assert_eq!(session.action_counter, 1);
        // The selection stays active, re-anchored at the new location.
        let plane: Vec<CellPoint> = session.selection.borrow().plane().iter().collect();
        assert!(plane.contains(&point(4, 2)));
        assert!(plane.contains(&point(4, 3)));
        assert!(!plane.contains(&point(1, 1)));
    }

    #[test]
    fn move_without_a_selection_offsets_the_layer_through_its_move_block() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Move);
        apply_brush(&mut session.canvas, point(1, 1), brush_cell('#'));

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(1, 1),
            bounds,
            flat_view(),
            0,
        );
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(4, 1),
            bounds,
            flat_view(),
        );
        // The pending offset previews through the render path before commit.
        assert_eq!(
            strokes.pending_move_offset(),
            Some(WorldPoint { x: 3, y: 0, z: 0 })
        );
        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());

        // Raster data is untouched; the offset landed on the active layer's
        // move block covering the current breath.
        assert_eq!(
            session.canvas.get(&point(1, 1)).unwrap().graphic,
            CellGraphic::Glyph('#')
        );
        assert_eq!(session.action_counter, 0);
        let offset = session.document.move_offset_for_layer(&session.layer_id, 0);
        assert_eq!(offset, WorldPoint { x: 3, y: 0, z: 0 });
        // The preview clears once the offset is committed.
        assert_eq!(strokes.pending_move_offset(), None);
    }

    #[test]
    fn cancel_drops_an_in_flight_vector_move_without_committing() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Move);
        apply_brush(&mut session.canvas, point(1, 1), brush_cell('#'));

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(1, 1),
            bounds,
            flat_view(),
            0,
        );
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(4, 1),
            bounds,
            flat_view(),
        );
        strokes.cancel(PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());

        assert_eq!(
            session.document.move_offset_for_layer(&session.layer_id, 0),
            WorldPoint::origin()
        );
    }

    #[test]
    fn move_drag_builds_a_two_phase_flash_preview() {
        let vivid = CellColor::Flat([1.0, 0.0, 0.0, 1.0]);
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Move);
        apply_brush(&mut session.canvas, point(1, 1), brush_cell('#'));
        session
            .selection
            .borrow_mut()
            .apply_plane_points_with_mode([point(1, 1)], SelectionMode::Replace);

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, 0),
            bounds,
            flat_view(),
            0,
        );
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(2, 1),
            bounds,
            flat_view(),
        );

        // Two flash phases over the origin cell plus the destination cell.
        let groups = strokes.overlay_cell_groups(&mut session.ctx(), flat_view(), vivid);
        let overlay_cells: Vec<_> = groups.iter().flat_map(|group| group.iter_cells()).collect();
        assert!(overlay_cells.len() >= 4);

        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());
    }

    #[test]
    fn move_drag_follows_a_mid_drag_focus_depth_scroll_to_the_new_depth() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Move);
        apply_brush(&mut session.canvas, point(1, 1), brush_cell('#'));
        session
            .selection
            .borrow_mut()
            .apply_plane_points_with_mode([point(1, 1)], SelectionMode::Replace);

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, 0),
            bounds,
            flat_view(),
            0,
        );
        // Drag right two cells on the z=0 plane…
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(2, 0),
            bounds,
            flat_view(),
        );
        // …then the user scrolls the focus depth to z=2: the same cursor
        // view position now maps to a world point two units deeper, and
        // that depth delta joins the accumulated offset.
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point_at(2, 0, 2),
            bounds,
            flat_view(),
        );
        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());

        // The move lands on the new depth, not the origin's.
        assert!(session.canvas.get(&point(1, 1)).is_none());
        assert!(session.canvas.get(&point_at(3, 1, 0)).is_none());
        assert_eq!(
            session.canvas.get(&point_at(3, 1, 2)).unwrap().graphic,
            CellGraphic::Glyph('#')
        );
        let plane: Vec<CellPoint> = session.selection.borrow().plane().iter().collect();
        assert!(plane.contains(&point_at(3, 1, 2)));
    }

    #[test]
    fn move_drag_rebases_its_offset_when_the_view_rotates_mid_drag() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Move);
        apply_brush(&mut session.canvas, point(0, 0), brush_cell('#'));
        session
            .selection
            .borrow_mut()
            .apply_plane_points_with_mode([point(0, 0)], SelectionMode::Replace);

        // PosZ view: right is East (+x), up is Top (+y).
        let posz = flat_view();
        // PosX view: right is North (-y), up is Top (+y), depth is East (+x).
        let posx = thaum_renderer_domain::camera_view_orientation_for_camera(
            CameraSwing::PosX,
            CameraRoll::Deg0,
        );

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, 0),
            bounds,
            posz,
            0,
        );
        // Drag three cells right in the PosZ view.
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(3, 0),
            bounds,
            posz,
        );
        // The user swings to the PosX view: the still cursor's world point
        // re-bases onto the new plane; that jump is noise, not motion.
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, -3),
            bounds,
            posx,
        );
        // Then the user drags two more cells right — now along North.
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            point(0, -5),
            bounds,
            posx,
        );
        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), posx, 0, false);
        assert!(errors.is_empty());

        // The displacement followed the cursor in view space: three east
        // before the swing, two north after it.
        assert!(session.canvas.get(&point(0, 0)).is_none());
        assert_eq!(
            session.canvas.get(&point(3, -2)).unwrap().graphic,
            CellGraphic::Glyph('#')
        );
        let plane: Vec<CellPoint> = session.selection.borrow().plane().iter().collect();
        assert!(plane.contains(&point(3, -2)));
    }

    // ---- simulated user draws (project 6kbosu52) ------------------------
    // Each test plays a real pointer interaction through the one seam the
    // entrypoint uses: press seeds the authored glyph, cell-local drag
    // samples edit the comparison tile, release commits once.

    /// Three shaped tiles: a near-empty `.`, a ring `o` (border full, center
    /// empty), and a fully-covered `#`. Nearest-glyph resolution is then
    /// exact, and a center sweep walks `o` → `#` deterministically.
    struct DetailerFadeTiles;
    impl thaum_renderer_domain::shape_fade::neighbor_graph::FadeTileProvider for DetailerFadeTiles {
        fn tiles(&self) -> Vec<(char, thaum_renderer_domain::GlyphTileRaster)> {
            let mut tile = |border: u8, center: u8| {
                let mut alpha = vec![border; 16];
                for y in 1..3 {
                    for x in 1..3 {
                        alpha[y * 4 + x] = center;
                    }
                }
                thaum_renderer_domain::GlyphTileRaster {
                    width: 4,
                    height: 4,
                    alpha,
                }
            };
            // The space glyph's all-zero tile is a real GUI candidate: it
            // must lose to inked candidates for additive resolves and win
            // only for subtractive erase. '.' is the smallest real ink mark
            // (one subpixel), the additive resolve's floor.
            let mut dot = vec![0u8; 16];
            dot[2 * 4 + 2] = 255;
            let dot = thaum_renderer_domain::GlyphTileRaster {
                width: 4,
                height: 4,
                alpha: dot,
            };
            vec![
                (' ', tile(0, 0)),
                ('.', dot),
                ('o', tile(255, 0)),
                ('#', tile(255, 255)),
            ]
        }
    }

    /// Cell-local samples covering the tile's four center pixels.
    const CENTER_SWEEP: [[f32; 2]; 4] = [[0.3, 0.3], [0.7, 0.3], [0.3, 0.7], [0.7, 0.7]];

    fn authored_glyph_cell(graphic: char, color: PaintColor) -> PaintedCell {
        PaintedCell {
            facing: CellFacing::PosZ,
            graphic: CellGraphic::Glyph(graphic),
            color,
            weight_index: 0,
            shader_stack: Vec::new(),
        }
    }

    /// Simulates one detailer drag: each sample carries the cell it lands in
    /// and its cell-local position inside that cell, mirroring a real drag
    /// crossing cells. Brush size 1.
    fn draw_sweep(
        strokes: &mut CanvasPointerStrokes,
        ctx: &mut CanvasPointerContext<'_>,
        samples: &[(CellPoint, [f32; 2])],
    ) {
        for (position, local) in samples {
            strokes.paint_detailer_at_cell_local(ctx, PaintHand::Left, *position, *local, 1);
        }
    }

    /// One cell's worth of samples: `samples` cell-local positions, all in
    /// `position`.
    fn sweep_in_cell(position: CellPoint, samples: &[[f32; 2]]) -> Vec<(CellPoint, [f32; 2])> {
        samples.iter().map(|local| (position, *local)).collect()
    }

    #[test]
    fn detailer_press_sweep_release_commits_one_graphic_only_nearest_glyph() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        apply_brush(
            &mut session.canvas,
            point(0, 0),
            authored_glyph_cell('o', PaintColor::FlatRgb(10, 20, 30)),
        );
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        {
            let mut ctx = session.ctx();
            ctx.graphic_fade = Some(&fade);
            ctx.detailer_session = Some(&detailer);
            strokes.begin_press(
                &mut ctx,
                PaintHand::Left,
                point(0, 0),
                bounds,
                flat_view(),
                0,
            );
        }
        // A fresh press has not moved ink: it previews nothing yet, even
        // though its resolve (seed glyph barred) would name some other
        // glyph. Only the sweep's ink puts this cell on the commit track.
        assert_eq!(detailer.borrow().pending_at(&point(0, 0)), None);

        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(0, 0), &CENTER_SWEEP),
        );
        // The center sweep filled the ring's empty middle: exactly `#`.
        assert_eq!(
            detailer
                .borrow()
                .pending_at(&point(0, 0))
                .map(|(g, _, _)| g),
            Some('#')
        );

        // The live preview mirrors exactly what release will paint: one
        // pending cell at the authored position, no old/new flash pair.
        let overlay = {
            let mut ctx = session.ctx();
            ctx.graphic_fade = Some(&fade);
            ctx.detailer_session = Some(&detailer);
            strokes.overlay_cell_groups(
                &mut ctx,
                flat_view(),
                CellColor::Flat([0.5, 1.0, 0.75, 1.0]),
            )
        };
        let overlay_cells: Vec<_> = overlay
            .iter()
            .flat_map(|group| group.iter_cells())
            .collect();
        assert_eq!(overlay_cells.len(), 1);
        assert_eq!(overlay_cells[0].position, point(0, 0));
        assert_eq!(overlay_cells[0].graphic, CellGraphic::Glyph('#'));

        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());

        // Exactly one document write; color, weight, and facing are
        // bit-identical to the authored cell.
        assert_eq!(session.action_counter, 1);
        let painted = session.canvas.get(&point(0, 0)).unwrap();
        assert_eq!(painted.graphic, CellGraphic::Glyph('#'));
        assert_eq!(painted.color, PaintColor::FlatRgb(10, 20, 30));
        assert_eq!(painted.weight_index, 0);
        assert_eq!(painted.facing, CellFacing::PosZ);
        assert!(!detailer.borrow().is_active());
        assert_eq!(detailer.borrow().pending_at(&point(0, 0)), None);
    }

    /// J 2026-12-06: additive Detailer color is evaluated from the same
    /// pending resolve used by both preview and release. A full re-stroke of
    /// the ring's existing ink goes fully to the hand color.
    #[test]
    fn detailer_additive_color_preview_matches_the_committed_color() {
        let mut session = Session::new();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
            tool_state.set_color_for_hand(PaintHand::Left, PaintColor::flat_rgb(200, 150, 100));
        }
        apply_brush(
            &mut session.canvas,
            point(0, 0),
            authored_glyph_cell('o', PaintColor::flat_rgb(10, 20, 30)),
        );
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));
        let mut strokes = CanvasPointerStrokes::new();

        strokes.begin_press(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Left,
            point(0, 0),
            canvas_bounds(),
            flat_view(),
            0,
        );
        // Covers every ring pixel, so the ratio is 1.0 and the color is the
        // left hand's selected color. It also fills the center, resolving o
        // to # and putting the live candidate on the preview track.
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(0, 0), &full_sweep()),
        );
        assert_eq!(
            detailer.borrow().pending_at(&point(0, 0)),
            Some(('#', CellWeight::ZERO, Some([200, 150, 100])))
        );

        let preview = {
            let mut ctx = session.ctx();
            ctx.graphic_fade = Some(&fade);
            ctx.detailer_session = Some(&detailer);
            strokes.overlay_cell_groups(
                &mut ctx,
                flat_view(),
                CellColor::Flat([0.5, 1.0, 0.75, 1.0]),
            )
        };
        let preview_cell = preview
            .iter()
            .flat_map(|group| group.iter_cells())
            .next()
            .expect("the pending Detailer candidate renders a preview");
        assert_eq!(
            preview_cell.color,
            CellColor::Flat([200.0 / 255.0, 150.0 / 255.0, 100.0 / 255.0, 1.0])
        );

        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());
        assert_eq!(
            session.canvas.get(&point(0, 0)).unwrap().color,
            PaintColor::flat_rgb(200, 150, 100)
        );
    }

    /// J 2026-12-06: the normal Edit → color lock is a real Detailer gate,
    /// not merely a disabled UI token. It preserves both preview and commit.
    #[test]
    fn detailer_color_lock_preserves_the_existing_color_in_preview_and_commit() {
        let mut session = Session::new();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
            tool_state.set_color_for_hand(PaintHand::Left, PaintColor::flat_rgb(200, 150, 100));
            tool_state.toggle_edit_channel_for_hand(PaintHand::Left, PaintChannel::Color);
        }
        apply_brush(
            &mut session.canvas,
            point(0, 0),
            authored_glyph_cell('o', PaintColor::flat_rgb(10, 20, 30)),
        );
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));
        let mut strokes = CanvasPointerStrokes::new();
        strokes.begin_press(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Left,
            point(0, 0),
            canvas_bounds(),
            flat_view(),
            0,
        );
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(0, 0), &full_sweep()),
        );
        assert_eq!(
            detailer.borrow().pending_at(&point(0, 0)),
            Some(('#', CellWeight::ZERO, None))
        );

        let preview = {
            let mut ctx = session.ctx();
            ctx.graphic_fade = Some(&fade);
            ctx.detailer_session = Some(&detailer);
            strokes.overlay_cell_groups(
                &mut ctx,
                flat_view(),
                CellColor::Flat([0.5, 1.0, 0.75, 1.0]),
            )
        };
        let preview_cell = preview
            .iter()
            .flat_map(|group| group.iter_cells())
            .next()
            .expect("the pending Detailer candidate renders a preview");
        assert_eq!(
            preview_cell.color,
            CellColor::Flat([10.0 / 255.0, 20.0 / 255.0, 30.0 / 255.0, 1.0])
        );

        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());
        assert_eq!(
            session.canvas.get(&point(0, 0)).unwrap().color,
            PaintColor::flat_rgb(10, 20, 30)
        );
    }

    #[test]
    fn detailer_color_mode_switches_between_free_and_indexed_blends() {
        let resolve_preview_color = |indexed: bool| {
            let mut session = Session::new();
            {
                let tool_state = session.tool_state.get_mut();
                tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
                tool_state.set_color_for_hand(PaintHand::Left, PaintColor::flat_rgb(200, 0, 0));
                tool_state.set_brush_size_for_hand(PaintHand::Left, 2);
                tool_state.set_detailer_indexed_color_for_hand(PaintHand::Left, indexed);
                tool_state.set_file_palette(vec![[0, 0, 0], [40, 0, 0]]);
            }
            apply_brush(
                &mut session.canvas,
                point(0, 0),
                authored_glyph_cell('o', PaintColor::flat_rgb(0, 0, 0)),
            );
            let fade = ShapeFade::build(&DetailerFadeTiles);
            let detailer = Rc::new(RefCell::new(DetailerSession::default()));
            let mut strokes = CanvasPointerStrokes::new();
            strokes.begin_press(
                &mut session.detailer_ctx(&fade, &detailer),
                PaintHand::Left,
                point(0, 0),
                canvas_bounds(),
                flat_view(),
                0,
            );
            // A 2×2 stamp catches three of the ring's twelve ink pixels and
            // one blank center pixel: 3 / 12 = 0.25, so free mode produces
            // RGB(50, 0, 0). Indexed mode must snap that same value through
            // the document palette to RGB(40, 0, 0).
            strokes.paint_detailer_at_cell_local(
                &mut session.detailer_ctx(&fade, &detailer),
                PaintHand::Left,
                point(0, 0),
                [0.3, 0.3],
                2,
            );
            let color = detailer
                .borrow()
                .pending_at(&point(0, 0))
                .and_then(|(_, _, color)| color)
                .expect("the changed additive stroke resolves a color preview");
            color
        };

        assert_eq!(resolve_preview_color(false), [50, 0, 0]);
        assert_eq!(resolve_preview_color(true), [40, 0, 0]);
    }

    /// J 2026-11-09: "it shouldnt snap, it should really feel fluid like
    /// just drawing over multiple cells simply with this detailer tool" —
    /// a size-2 footprint anchored at a cell's left edge spills its left
    /// subpixel column into the left neighbor's buffer, seeding it under
    /// the same guards, and release commits both cells.
    /// Two weights with disjoint shape vocabularies: weight ZERO carries
    /// the ring `o` and the dot `.`, weight ONE carries only the full `#`.
    struct WeightSplitTiles;
    impl thaum_renderer_domain::shape_fade::neighbor_graph::WeightedFadeTileProvider
        for WeightSplitTiles
    {
        fn weight_count(&self) -> usize {
            2
        }
        fn tiles_at_weight(
            &self,
            weight: CellWeight,
        ) -> Vec<(char, thaum_renderer_domain::GlyphTileRaster)> {
            let mut ring = vec![255u8; 16];
            for y in 1..3 {
                for x in 1..3 {
                    ring[y * 4 + x] = 0;
                }
            }
            let mut dot = vec![0u8; 16];
            dot[2 * 4 + 2] = 255;
            let tile = |alpha: Vec<u8>| thaum_renderer_domain::GlyphTileRaster {
                width: 4,
                height: 4,
                alpha,
            };
            match weight {
                CellWeight::ONE => vec![('#', tile(vec![255; 16]))],
                _ => vec![('o', tile(ring)), ('.', tile(dot))],
            }
        }
    }

    /// J 2026-11-09 multi-weight: with the toggle on and the weight channel
    /// unlocked, a stroke on a weight-ZERO ring resolves to weight ONE's
    /// full block and the commit authors that weight onto the cell.
    #[test]
    fn multi_weight_resolve_commits_the_winning_glyphs_weight() {
        let mut session = Session::new();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
            tool_state.set_detailer_multi_weight_for_hand(PaintHand::Left, true);
        }
        apply_brush(
            &mut session.canvas,
            point(0, 0),
            authored_glyph_cell('o', PaintColor::FlatRgb(10, 20, 30)),
        );
        session.canvas.get_mut(&point(0, 0)).unwrap().weight_index = 0;
        let fade = ShapeFade::build_weighted(&WeightSplitTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));

        let mut strokes = CanvasPointerStrokes::new();
        strokes.begin_press(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Left,
            point(0, 0),
            canvas_bounds(),
            flat_view(),
            0,
        );
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(0, 0), &CENTER_SWEEP),
        );
        // The filled ring matches weight ONE's full block exactly; the
        // resolve names that weight for the commit.
        assert_eq!(
            detailer.borrow().pending_at(&point(0, 0)),
            Some(('#', CellWeight::ONE, None))
        );

        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());
        let painted = session.canvas.get(&point(0, 0)).unwrap();
        assert_eq!(painted.graphic, CellGraphic::Glyph('#'));
        assert_eq!(painted.weight_index, 1, "the winning weight is authored");
        // The cell's other authored state (color) survives the weight change.
        assert_eq!(painted.color, PaintColor::FlatRgb(10, 20, 30));
    }

    /// J 2026-11-09: a locked weight channel forces the resolve to stay
    /// scoped to the cell's own weight even with multi-weight on — the
    /// weight stays the cell's and the other authored changes keep.
    #[test]
    fn a_locked_weight_channel_keeps_the_resolve_weight_scoped() {
        let mut session = Session::new();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
            tool_state.set_detailer_multi_weight_for_hand(PaintHand::Left, true);
            tool_state.toggle_edit_channel_for_hand(PaintHand::Left, PaintChannel::Weight);
        }
        apply_brush(
            &mut session.canvas,
            point(0, 0),
            authored_glyph_cell('o', PaintColor::FlatRgb(10, 20, 30)),
        );
        session.canvas.get_mut(&point(0, 0)).unwrap().weight_index = 0;
        let fade = ShapeFade::build_weighted(&WeightSplitTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));

        let mut strokes = CanvasPointerStrokes::new();
        strokes.begin_press(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Left,
            point(0, 0),
            canvas_bounds(),
            flat_view(),
            0,
        );
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(0, 0), &CENTER_SWEEP),
        );
        // Weight ZERO has no full block: the same sweep cannot reach weight
        // ONE's `#` and stays inside weight ZERO's own vocabulary.
        let resolved = detailer.borrow().pending_at(&point(0, 0));
        assert_eq!(resolved.map(|(g, _, _)| g), Some('.'));
        assert_eq!(resolved.map(|(_, w, _)| w), Some(CellWeight::ZERO));

        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());
        let painted = session.canvas.get(&point(0, 0)).unwrap();
        assert_eq!(painted.weight_index, 0, "the cell's weight never moves");
    }

    #[test]
    fn an_edge_anchored_footprint_spills_into_the_adjacent_cell() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Left,
            point(0, 0),
            bounds,
            flat_view(),
            0,
        );
        // Pointer at cell-local (0.02, 0.4): the continuous position maps to
        // subcell column 0, and the size-2 footprint starts at column -1 —
        // half the brush lands in the left neighbor.
        strokes.paint_detailer_at_cell_local(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Left,
            point(0, 0),
            [0.02, 0.4],
            2,
        );
        // Both cells preview: the pointer's cell and the spilled neighbor.
        assert!(detailer.borrow().pending_at(&point(0, 0)).is_some());
        assert!(detailer
            .borrow()
            .pending_at(&CellPoint { x: -1, y: 0, z: 0 })
            .is_some());

        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());
        assert_eq!(session.action_counter, 1, "one stroke, one staged action");
        // Both cells committed something: the neighbor was seeded additively
        // on blank and resolves to the smallest ink mark.
        assert!(session.canvas.get(&point(0, 0)).is_some());
        assert!(session
            .canvas
            .get(&CellPoint { x: -1, y: 0, z: 0 })
            .is_some());
    }

    #[test]
    fn a_large_detailer_footprint_seeds_every_cell_it_overlaps() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));
        let mut strokes = CanvasPointerStrokes::new();
        strokes.begin_press(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Left,
            point(0, 0),
            canvas_bounds(),
            flat_view(),
            0,
        );

        // A 9px circular footprint centered in a 4×4 comparison tile reaches
        // a 3×3 cell region. This guards the large-size decomposition from
        // regressing to its former hard-coded 5px range.
        strokes.paint_detailer_at_cell_local(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Left,
            point(0, 0),
            [0.5, 0.5],
            9,
        );
        for y in -1..=1 {
            for x in -1..=1 {
                assert!(
                    detailer.borrow().has_stroke_at(&CellPoint { x, y, z: 0 }),
                    "large footprint missed ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn a_large_detailer_footprint_follows_the_camera_view_plane() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));
        let mut strokes = CanvasPointerStrokes::new();
        let side_view = camera_view_orientation_for_camera(CameraSwing::PosX, CameraRoll::Deg0);
        strokes.begin_press(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Left,
            point(0, 0),
            canvas_bounds(),
            side_view,
            0,
        );
        strokes.paint_detailer_at_cell_local_in_view(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Left,
            point(0, 0),
            [0.5, 0.5],
            9,
            side_view,
        );

        // PosX sees the YZ plane. The same 3×3 view stamp therefore spreads
        // in world Y/Z, not the old hard-coded X/Y plane.
        for y in -1..=1 {
            for x in -1..=1 {
                let world = unproject_view_relative_to_world(
                    side_view,
                    WorldPoint::origin(),
                    ViewRelativePoint {
                        right: x,
                        up: -y,
                        depth: 0,
                    },
                );
                assert!(detailer.borrow().has_stroke_at(&CellPoint {
                    x: world.x,
                    y: world.y,
                    z: world.z,
                }));
            }
        }
        assert!(
            !detailer.borrow().has_stroke_at(&point(-1, -1)),
            "large side-view stamps must not spread in the old X/Y plane"
        );
    }

    /// Cell-local samples covering every subpixel of the tests' 4x4 tile:
    /// one sample per buffer pixel.
    fn full_sweep() -> Vec<[f32; 2]> {
        (0..4)
            .flat_map(|y| {
                (0..4)
                    .map(move |x| [(x as f32 + 0.5) / 4.0, (y as f32 + 0.5) / 4.0])
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn tile_alpha_sum(fade: &ShapeFade, glyph: char) -> u32 {
        fade.glyph_tile_at_weight(
            glyph,
            thaum_renderer_domain::CellWeight::from_index_clamped(0),
        )
        .map(|tile| tile.alpha.iter().map(|&a| a as u32).sum())
        .unwrap_or(0)
    }

    /// J's first acceptance bar: additive Detailer on an EMPTY cell must
    /// commit a valid inked glyph — the tool authors new graphics, not only
    /// edits existing ones.
    #[test]
    fn detailer_add_on_an_empty_cell_commits_a_valid_inked_glyph() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        session
            .tool_state
            .get_mut()
            .set_detailer_mode_for_hand(PaintHand::Left, DetailerMode::Additive);
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        {
            let mut ctx = session.ctx();
            ctx.graphic_fade = Some(&fade);
            ctx.detailer_session = Some(&detailer);
            strokes.begin_press(
                &mut ctx,
                PaintHand::Left,
                point(2, 2),
                bounds,
                flat_view(),
                0,
            );
        }
        assert!(detailer.borrow().is_active());

        // Fill every subpixel of the empty buffer with additive ink.
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(2, 2), &full_sweep()),
        );
        assert_eq!(
            detailer
                .borrow()
                .pending_at(&point(2, 2))
                .map(|(g, _, _)| g),
            Some('#')
        );

        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());

        // The empty position now holds a real glyph cell with actual ink.
        assert_eq!(session.action_counter, 1);
        let painted = session.canvas.get(&point(2, 2)).unwrap();
        assert_eq!(painted.graphic, CellGraphic::Glyph('#'));
        assert!(tile_alpha_sum(&fade, '#') > 0);
        assert!(!detailer.borrow().is_active());
    }

    /// J's 2026-11-09 GUI failure: sparse additive marks (a fast drag gives
    /// each crossed cell only a pixel or two of ink) resolved to the blank
    /// space glyph, so the commit wrote invisible cells and the canvas
    /// looked untouched. Additive resolve now excludes the blank candidate,
    /// so even the sparsest mark commits a real inked glyph.
    #[test]
    fn detailer_sparse_additive_mark_commits_a_real_inked_glyph_not_the_blank() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        session
            .tool_state
            .get_mut()
            .set_detailer_mode_for_hand(PaintHand::Left, DetailerMode::Additive);
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        {
            let mut ctx = session.ctx();
            ctx.graphic_fade = Some(&fade);
            ctx.detailer_session = Some(&detailer);
            strokes.begin_press(
                &mut ctx,
                PaintHand::Left,
                point(2, 2),
                bounds,
                flat_view(),
                0,
            );
        }

        // One subpixel of ink — the sparsest mark a drag can leave.
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(2, 2), &[[0.05, 0.05]]),
        );
        assert_eq!(
            detailer
                .borrow()
                .pending_at(&point(2, 2))
                .map(|(g, _, _)| g),
            Some('.'),
            "the sparsest additive mark resolves to the smallest inked glyph, never the blank"
        );

        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());

        assert_eq!(session.action_counter, 1, "a real mark commits");
        let painted = session.canvas.get(&point(2, 2)).unwrap();
        assert_ne!(
            painted.graphic,
            CellGraphic::Glyph(' '),
            "the blank glyph is never an additive commit"
        );
        assert_eq!(painted.graphic, CellGraphic::Glyph('.'));
    }

    /// A stroke that never moves its buffer off the cell's authored glyph
    /// writes nothing at all — no preview, no staged invisible overwrite.
    /// (The resolve bars the seed glyph, so the visible-change gate —
    /// buffer still equal to its seed — is what keeps this a no-op.)
    #[test]
    fn detailer_resolve_landing_back_on_the_authored_glyph_commits_nothing() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        session
            .tool_state
            .get_mut()
            .set_detailer_mode_for_hand(PaintHand::Left, DetailerMode::Subtractive);
        apply_brush(
            &mut session.canvas,
            point(2, 2),
            authored_glyph_cell('o', PaintColor::FlatRgb(10, 20, 30)),
        );
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        {
            let mut ctx = session.ctx();
            ctx.graphic_fade = Some(&fade);
            ctx.detailer_session = Some(&detailer);
            strokes.begin_press(
                &mut ctx,
                PaintHand::Left,
                point(2, 2),
                bounds,
                flat_view(),
                0,
            );
        }

        // Subtract ink out and add it back: the buffer ends exactly at its
        // seed, the stroke did move ink, but the resolve lands back on 'o'.
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(2, 2), &CENTER_SWEEP),
        );
        for _ in 0..255 {
            strokes.paint_detailer_at_cell_local(
                &mut session.detailer_ctx(&fade, &detailer),
                PaintHand::Left,
                point(2, 2),
                [0.3, 0.3],
                1,
            );
        }
        // The buffer never left its seed ('o''s center was already empty,
        // so the subtract sweep and the dabs moved no ink): the
        // visible-change gate previews and stages nothing.
        assert_eq!(detailer.borrow().pending_at(&point(2, 2)), None);

        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());

        assert_eq!(
            session.action_counter, 0,
            "a resolve that lands back on the authored glyph stages no write"
        );
        let painted = session.canvas.get(&point(2, 2)).unwrap();
        assert_eq!(painted.graphic, CellGraphic::Glyph('o'));
    }

    /// J's second acceptance bar: subtractive Detailer on an authored glyph
    /// must commit a graphic that covers strictly LESS alpha.
    #[test]
    fn detailer_subtract_on_a_glyph_cell_commits_less_alpha() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        session
            .tool_state
            .get_mut()
            .set_detailer_mode_for_hand(PaintHand::Left, DetailerMode::Subtractive);
        apply_brush(
            &mut session.canvas,
            point(0, 0),
            authored_glyph_cell('o', PaintColor::FlatRgb(10, 20, 30)),
        );
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));
        let alpha_before = tile_alpha_sum(&fade, 'o');
        assert!(alpha_before > 0);

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        {
            let mut ctx = session.ctx();
            ctx.graphic_fade = Some(&fade);
            ctx.detailer_session = Some(&detailer);
            strokes.begin_press(
                &mut ctx,
                PaintHand::Left,
                point(0, 0),
                bounds,
                flat_view(),
                0,
            );
        }

        // Erase every subpixel: the buffer bottoms out empty and resolves
        // to the blank glyph (a valid full erase — subtract keeps the blank
        // candidate, unlike additive).
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(0, 0), &full_sweep()),
        );
        assert_eq!(
            detailer
                .borrow()
                .pending_at(&point(0, 0))
                .map(|(g, _, _)| g),
            Some(' ')
        );

        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());

        assert!(
            session.canvas.get(&point(0, 0)).is_none(),
            "a fully erased Detailer cell must use the shared empty-cell write seam"
        );
        assert!(tile_alpha_sum(&fade, ' ') < alpha_before);
    }

    /// A persisted blank is logically empty. Detailer must therefore author
    /// over it exactly as it would over an absent cell, rather than preserving
    /// stale blank-cell appearance metadata in the resulting shared patch.
    #[test]
    fn detailer_add_on_legacy_blank_authors_a_fresh_hand_cell() {
        let mut session = Session::new();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
            tool_state.set_color_for_hand(PaintHand::Left, PaintColor::flat_rgb(200, 150, 100));
        }
        session.canvas.insert(
            point(0, 0),
            authored_glyph_cell(' ', PaintColor::flat_rgb(10, 20, 30)),
        );
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));
        let mut strokes = CanvasPointerStrokes::new();
        strokes.begin_press(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Left,
            point(0, 0),
            canvas_bounds(),
            flat_view(),
            0,
        );
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(0, 0), &full_sweep()),
        );
        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        assert!(strokes
            .finish_pointer_stroke(
                &mut session.detailer_ctx(&fade, &detailer),
                flat_view(),
                0,
                false,
            )
            .is_empty());

        let painted = session.canvas.get(&point(0, 0)).unwrap();
        assert_eq!(painted.graphic, CellGraphic::Glyph('#'));
        assert_eq!(painted.color, PaintColor::flat_rgb(200, 150, 100));
    }

    #[test]
    fn detailer_fast_click_without_painting_releases_the_authored_glyph() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        apply_brush(
            &mut session.canvas,
            point(2, 2),
            authored_glyph_cell('o', PaintColor::FlatRgb(10, 20, 30)),
        );
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        {
            let mut ctx = session.ctx();
            ctx.graphic_fade = Some(&fade);
            ctx.detailer_session = Some(&detailer);
            strokes.begin_press(
                &mut ctx,
                PaintHand::Left,
                point(2, 2),
                bounds,
                flat_view(),
                0,
            );
        }
        // Press and release with no drag sample in between: the seeded
        // buffer resolves back to the authored glyph, and the empty diff
        // stages nothing — no write, no undo step, never stuck active.
        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());
        assert_eq!(session.action_counter, 0);
        let painted = session.canvas.get(&point(2, 2)).unwrap();
        assert_eq!(painted.graphic, CellGraphic::Glyph('o'));
        assert_eq!(painted.color, PaintColor::FlatRgb(10, 20, 30));
        assert_eq!(painted.weight_index, 0);
        assert!(!detailer.borrow().is_active());
        assert!(detailer.borrow_mut().take_pending_commits().is_empty());
    }

    #[test]
    fn chrome_captured_detailer_stroke_cancels_without_committing() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        apply_brush(
            &mut session.canvas,
            point(0, 0),
            authored_glyph_cell('o', PaintColor::FlatRgb(10, 20, 30)),
        );
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        {
            let mut ctx = session.ctx();
            ctx.graphic_fade = Some(&fade);
            ctx.detailer_session = Some(&detailer);
            strokes.begin_press(
                &mut ctx,
                PaintHand::Left,
                point(0, 0),
                bounds,
                flat_view(),
                0,
            );
        }
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(0, 0), &CENTER_SWEEP),
        );
        assert_eq!(
            detailer
                .borrow()
                .pending_at(&point(0, 0))
                .map(|(g, _, _)| g),
            Some('#')
        );

        // The user's cursor was captured by chrome mid-stroke: the stroke is
        // cancelled and its release becomes a no-op — no document write.
        strokes
            .cancel_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());
        assert_eq!(session.action_counter, 0);
        let painted = session.canvas.get(&point(0, 0)).unwrap();
        assert_eq!(painted.graphic, CellGraphic::Glyph('o'));
        assert_eq!(painted.color, PaintColor::FlatRgb(10, 20, 30));
    }

    #[test]
    fn other_hand_cannot_paint_or_release_the_active_detailer_stroke() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        apply_brush(
            &mut session.canvas,
            point(0, 0),
            authored_glyph_cell('o', PaintColor::FlatRgb(10, 20, 30)),
        );
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        {
            let mut ctx = session.ctx();
            ctx.graphic_fade = Some(&fade);
            ctx.detailer_session = Some(&detailer);
            strokes.begin_press(
                &mut ctx,
                PaintHand::Left,
                point(0, 0),
                bounds,
                flat_view(),
                0,
            );
        }
        // The other hand's samples and release never touch the stroke.
        strokes.paint_detailer_at_cell_local(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Right,
            point(0, 0),
            [0.5, 0.5],
            1,
        );
        strokes.finish_detailer_for_hand(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Right,
        );
        assert!(detailer.borrow().is_active());

        // The owning hand paints first, then finishes: exactly one commit,
        // and the right hand's earlier release attempt committed nothing.
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(0, 0), &CENTER_SWEEP),
        );
        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());
        assert_eq!(session.action_counter, 1);
        assert_eq!(
            session.canvas.get(&point(0, 0)).unwrap().graphic,
            CellGraphic::Glyph('#')
        );
    }

    #[test]
    fn detailer_saturated_full_glyph_retouch_previews_and_commits_color_without_changing_shape() {
        let mut session = Session::new();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
            tool_state.set_color_for_hand(PaintHand::Left, PaintColor::flat_rgb(210, 120, 30));
        }
        apply_brush(
            &mut session.canvas,
            point(0, 0),
            authored_glyph_cell('#', PaintColor::flat_rgb(10, 20, 30)),
        );
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));
        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        strokes.begin_press(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Left,
            point(0, 0),
            bounds,
            flat_view(),
            0,
        );
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(0, 0), &CENTER_SWEEP),
        );
        let preview = detailer.borrow().pending_at(&point(0, 0)).expect("color preview");
        assert_eq!(preview.0, '#');
        assert_eq!(preview.2, Some([60, 45, 30]));
        strokes.finish_detailer_for_hand(
            &mut session.detailer_ctx(&fade, &detailer),
            PaintHand::Left,
        );
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());
        let painted = session.canvas.get(&point(0, 0)).expect("painted cell");
        assert_eq!(painted.graphic, CellGraphic::Glyph('#'));
        assert_eq!(painted.color, PaintColor::flat_rgb(60, 45, 30));
    }

    #[test]
    fn detailer_erase_sweep_lowers_ink_and_flipping_mode_mid_stroke_does_not_retarget() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        apply_brush(
            &mut session.canvas,
            point(0, 0),
            authored_glyph_cell('#', PaintColor::FlatRgb(10, 20, 30)),
        );
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        {
            let mut ctx = session.ctx();
            ctx.graphic_fade = Some(&fade);
            ctx.detailer_session = Some(&detailer);
            strokes.begin_press(
                &mut ctx,
                PaintHand::Left,
                point(0, 0),
                bounds,
                flat_view(),
                0,
            );
        }
        // Mid-stroke mode flip: the stroke captured Additive at begin, so
        // the hand's add/erase property change cannot retarget the live
        // stroke — it applies from the next press onward.
        session.tool_state.get_mut().set_detailer_mode_for_hand(
            PaintHand::Left,
            crate::tool_state::DetailerMode::Subtractive,
        );
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(0, 0), &CENTER_SWEEP),
        );
        // The stroke stayed additive on the fully-covered seed. Its shape
        // cannot gain ink, but the re-touched authored coverage still yields
        // a live color-only candidate; phase 2 below exercises the captured
        // mode's actual subtractive shape edit.
        assert_eq!(
            detailer.borrow().pending_at(&point(0, 0)).map(|(glyph, _, _)| glyph),
            Some('#')
        );

        strokes
            .cancel_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );

        // A fresh press now seeds with the flipped mode: erase lowers the
        // authored `#`'s center back out — resolving to the ring glyph `o`.
        {
            let mut ctx = session.ctx();
            ctx.graphic_fade = Some(&fade);
            ctx.detailer_session = Some(&detailer);
            strokes.begin_press(
                &mut ctx,
                PaintHand::Left,
                point(0, 0),
                bounds,
                flat_view(),
                0,
            );
        }
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(0, 0), &CENTER_SWEEP),
        );
        assert_eq!(
            detailer
                .borrow()
                .pending_at(&point(0, 0))
                .map(|(g, _, _)| g),
            Some('o')
        );
        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());
        let painted = session.canvas.get(&point(0, 0)).unwrap();
        assert_eq!(painted.graphic, CellGraphic::Glyph('o'));
        assert_eq!(painted.color, PaintColor::FlatRgb(10, 20, 30));
        assert_eq!(painted.weight_index, 0);
    }

    #[test]
    fn detailer_subtract_press_on_an_empty_cell_is_a_no_op() {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        session
            .tool_state
            .get_mut()
            .set_detailer_mode_for_hand(PaintHand::Left, DetailerMode::Subtractive);
        let fade = ShapeFade::build(&DetailerFadeTiles);
        let detailer = Rc::new(RefCell::new(DetailerSession::default()));

        let mut strokes = CanvasPointerStrokes::new();
        let bounds = canvas_bounds();
        {
            let mut ctx = session.ctx();
            ctx.graphic_fade = Some(&fade);
            ctx.detailer_session = Some(&detailer);
            strokes.begin_press(
                &mut ctx,
                PaintHand::Left,
                point(0, 0),
                bounds,
                flat_view(),
                0,
            );
        }
        // Nothing authored under the press and subtract has nothing to
        // erase: no stroke seeds, samples are ignored, and release commits
        // nothing. (Additive on an empty cell is the accepted seed path —
        // see `detailer_add_on_an_empty_cell_commits_a_valid_inked_glyph`.)
        assert!(!detailer.borrow().is_active());
        draw_sweep(
            &mut strokes,
            &mut session.detailer_ctx(&fade, &detailer),
            &sweep_in_cell(point(0, 0), &[[0.5, 0.5]]),
        );
        strokes
            .finish_detailer_for_hand(&mut session.detailer_ctx(&fade, &detailer), PaintHand::Left);
        let errors = strokes.finish_pointer_stroke(
            &mut session.detailer_ctx(&fade, &detailer),
            flat_view(),
            0,
            false,
        );
        assert!(errors.is_empty());
        assert_eq!(session.action_counter, 0);
        assert!(session.canvas.get(&point(0, 0)).is_none());
    }

    fn vector_session() -> Session {
        let mut session = Session::new();
        session
            .tool_state
            .get_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Vector);
        session
    }

    fn vector_press(
        strokes: &mut CanvasPointerStrokes,
        session: &mut Session,
        position: CellPoint,
    ) {
        strokes.begin_press(
            &mut session.ctx(),
            PaintHand::Left,
            position,
            canvas_bounds(),
            flat_view(),
            0,
        );
    }

    fn vector_drag(strokes: &mut CanvasPointerStrokes, session: &mut Session, position: CellPoint) {
        strokes.continue_drag(
            &mut session.ctx(),
            PaintHand::Left,
            position,
            canvas_bounds(),
            flat_view(),
        );
    }

    fn vector_release(strokes: &mut CanvasPointerStrokes, session: &mut Session) {
        let errors = strokes.finish_pointer_stroke(&mut session.ctx(), flat_view(), 0, false);
        assert!(errors.is_empty());
    }

    #[test]
    fn vector_press_opens_a_session_and_a_second_press_continues_it() {
        let mut session = vector_session();
        let mut strokes = CanvasPointerStrokes::new();
        vector_press(&mut strokes, &mut session, point(0, 0));
        assert!(strokes.vector_construction_open_for(PaintHand::Left));
        let construction = strokes.vector_construction_for(PaintHand::Left).unwrap();
        assert_eq!(construction.subpaths().len(), 1);
        assert_eq!(construction.subpaths()[0].points.len(), 1);
        vector_release(&mut strokes, &mut session);
        // The session stays open across the release — release never commits.
        assert!(strokes.vector_construction_open_for(PaintHand::Left));

        vector_press(&mut strokes, &mut session, point(3, 0));
        let construction = strokes.vector_construction_for(PaintHand::Left).unwrap();
        assert_eq!(construction.subpaths()[0].points.len(), 2, "continued");
        assert_eq!(
            construction.selection().unwrap(),
            VectorSelection {
                subpath: 0,
                point: 1,
                handle: None,
            }
        );
        vector_release(&mut strokes, &mut session);
        assert!(strokes.vector_construction_open_for(PaintHand::Left));
    }

    #[test]
    fn vector_overlay_previews_the_fill_cells_that_enter_will_commit() {
        let mut session = vector_session();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_graphic_for_hand(PaintHand::Left, CellGraphic::Glyph('F'));
            tool_state.set_stroke_source_for_hand(PaintHand::Left, None);
            tool_state.set_fill_source_for_hand(PaintHand::Left, Some(PaintHand::Left));
        }
        let mut strokes = CanvasPointerStrokes::new();
        for position in [point(0, 0), point(4, 0), point(4, 4), point(0, 4)] {
            vector_press(&mut strokes, &mut session, position);
            vector_release(&mut strokes, &mut session);
        }

        let groups = strokes.overlay_cell_groups(
            &mut session.ctx(),
            flat_view(),
            CellColor::Flat([1.0, 0.0, 0.0, 1.0]),
        );
        assert!(
            groups.iter().any(|group| {
                group.iter_cells().any(|cell| {
                    cell.position == point(2, 2) && cell.graphic == CellGraphic::Glyph('F')
                })
            }),
            "open vector previews its upcoming implicitly closed interior fill"
        );
    }

    #[test]
    fn vector_release_never_commits_and_commit_for_hand_paints_once() {
        let mut session = vector_session();
        {
            let tool_state = session.tool_state.get_mut();
            tool_state.set_graphic_for_hand(PaintHand::Left, CellGraphic::Glyph('S'));
            tool_state.set_stroke_source_for_hand(PaintHand::Left, Some(PaintHand::Left));
            tool_state.set_fill_source_for_hand(PaintHand::Left, None);
        }
        let mut strokes = CanvasPointerStrokes::new();
        vector_press(&mut strokes, &mut session, point(0, 0));
        vector_press(&mut strokes, &mut session, point(4, 0));
        // Press the first point with the open tail selected: the subpath
        // closes (the close precondition fires inside the press dispatch).
        vector_press(&mut strokes, &mut session, point(0, 0));
        vector_release(&mut strokes, &mut session);
        assert!(
            session.canvas.get(&point(2, 0)).is_none(),
            "release never commits"
        );

        // The explicit commit paints the whole session as one action and
        // clears it.
        let errors =
            strokes.commit_vector_construction_for_hand(&mut session.ctx(), PaintHand::Left, 0);
        assert!(errors.is_empty());
        assert!(!strokes.vector_construction_open_for(PaintHand::Left));
        assert!(session.canvas.get(&point(0, 0)).is_some(), "committed");
        assert!(session.canvas.get(&point(4, 0)).is_some());
        // A second commit is a no-op (the session is gone).
        let errors =
            strokes.commit_vector_construction_for_hand(&mut session.ctx(), PaintHand::Left, 0);
        assert!(errors.is_empty());
    }

    #[test]
    fn an_empty_space_double_click_pair_replaces_its_first_placements() {
        let mut session = vector_session();
        let mut strokes = CanvasPointerStrokes::new();
        // An open two-point subpath with its tail selected.
        vector_press(&mut strokes, &mut session, point(0, 0));
        vector_release(&mut strokes, &mut session);
        vector_press(&mut strokes, &mut session, point(4, 0));
        vector_release(&mut strokes, &mut session);

        // The pair's first click continues the selected tail to (8, 0).
        vector_press(&mut strokes, &mut session, point(8, 0));
        {
            let construction = strokes.vector_construction_for(PaintHand::Left).unwrap();
            assert_eq!(construction.subpaths().len(), 1);
            assert_eq!(construction.subpaths()[0].points.len(), 3);
        }
        vector_release(&mut strokes, &mut session);
        // The pair's second click undoes that placement and starts a
        // brand-new independent subpath at the same cell instead.
        vector_press(&mut strokes, &mut session, point(8, 0));
        {
            let construction = strokes.vector_construction_for(PaintHand::Left).unwrap();
            assert_eq!(construction.subpaths().len(), 2, "independent subpath");
            assert_eq!(
                construction.subpaths()[0].points.len(),
                2,
                "placement undone"
            );
            assert_eq!(construction.subpaths()[1].points.len(), 1);
            assert_eq!(construction.selection().unwrap().subpath, 1);
        }
        vector_release(&mut strokes, &mut session);
    }

    #[test]
    fn a_double_click_on_a_settled_point_toggles_its_handles() {
        let mut session = vector_session();
        let mut strokes = CanvasPointerStrokes::new();
        // Three placements; the middle point is the toggle target.
        vector_press(&mut strokes, &mut session, point(0, 0));
        vector_release(&mut strokes, &mut session);
        vector_press(&mut strokes, &mut session, point(4, 0));
        vector_release(&mut strokes, &mut session);
        vector_press(&mut strokes, &mut session, point(8, 0));
        vector_release(&mut strokes, &mut session);
        // The tail (8,0) is selected and its placement's pair window is
        // still pending — a press on the settled middle point clears it
        // (cell mismatch) without firing the pair.
        vector_press(&mut strokes, &mut session, point(4, 0));
        vector_release(&mut strokes, &mut session);
        // Now the rapid pair on the settled middle point: first click
        // selects, second click toggles its handles along the neighbor
        // tangent (J 2026-11-09).
        vector_press(&mut strokes, &mut session, point(4, 0));
        {
            let construction = strokes.vector_construction_for(PaintHand::Left).unwrap();
            assert!(construction.selected_point().unwrap().has_handles());
        }
        vector_release(&mut strokes, &mut session);
    }

    #[test]
    fn backspace_deletes_the_selected_point_and_the_last_delete_cancels() {
        let mut session = vector_session();
        let mut strokes = CanvasPointerStrokes::new();
        vector_press(&mut strokes, &mut session, point(0, 0));
        vector_release(&mut strokes, &mut session);
        vector_press(&mut strokes, &mut session, point(4, 0));
        vector_release(&mut strokes, &mut session);
        // The tail is selected: Backspace deletes it, the session stays.
        assert!(strokes.vector_delete_selected_point(PaintHand::Left));
        assert!(strokes.vector_construction_open_for(PaintHand::Left));
        {
            let construction = strokes.vector_construction_for(PaintHand::Left).unwrap();
            assert_eq!(construction.subpaths()[0].points.len(), 1);
            assert_eq!(construction.selection(), None, "selection clears");
        }
        // Re-select the last point and delete it: the session empties and
        // cancels without committing.
        vector_press(&mut strokes, &mut session, point(0, 0));
        vector_release(&mut strokes, &mut session);
        assert!(strokes.vector_delete_selected_point(PaintHand::Left));
        assert!(
            !strokes.vector_construction_open_for(PaintHand::Left),
            "cancelled"
        );
        assert!(
            session.canvas.get(&point(0, 0)).is_none(),
            "nothing committed"
        );
    }
}
