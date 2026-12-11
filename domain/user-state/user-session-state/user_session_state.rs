use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thaum_renderer_domain::{
    CellGraphic, CommandBar, ControlsProfile, LayerVisualizerMode, PersistedCommandBarState,
    PersistedRendererUiSessionState, SpriteGraphic,
};

use crate::{
    fill::FillConnectivity, tool_presets::ToolPreset, tool_state::ChannelMask, DetailerMode,
    DrawingSpaceWheelMode, HandState, PaintColor, PaintColorSlot, PaintHand, PaintTarget,
    PaintTool, SelectionMode, ToolState,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PainterUserSessionState {
    pub schema_version: u32,
    pub app_id: String,
    pub user_id: String,
    pub workspace_id: String,
    pub renderer: PersistedRendererUiSessionState,
    pub painter: PersistedPainterUiState,
    /// Per-user control-binding overrides over the painter's declared
    /// defaults. Rides the user session (never the document) so a user's
    /// remaps follow them across every document they open.
    #[serde(default = "ControlsProfile::new")]
    pub controls_profile: ControlsProfile,
    /// The user's chosen multiplayer display name. Rides the user session —
    /// the identity file is permanent and never rewritten; the cosmetic
    /// name is the user's to change.
    #[serde(default)]
    pub session_display_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedPainterUiState {
    pub drawing_space_wheel_mode: String,
    pub selection_mode: String,
    #[serde(default)]
    pub command_bar: PersistedCommandBarState,
    #[serde(default)]
    pub active_layer_id: Option<String>,
    /// Restored playhead breath. Boot clamps it to a breath the active layer's
    /// raster track actually covers, so a restored playhead can never sit in a
    /// raster gap where the layer renders nothing and strokes are rejected.
    #[serde(default)]
    pub current_breath: u32,
    /// Offscreen presentation resolution as a percentage of the window. This
    /// is machine-local user preference, never portable document truth.
    #[serde(default = "default_render_scale_percent")]
    pub render_scale_percent: u8,
    pub tool_state: PersistedToolState,
    /// The user's saved tool presets (J 2026-09-24): named two-hand
    /// tool+property snapshots. User bound, never file bound — they ride
    /// this machine-local session file and follow the user across every
    /// document. `default` keeps pre-preset session files loading as an
    /// empty list.
    #[serde(default)]
    pub tool_presets: Vec<ToolPreset>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedToolState {
    pub active_hand: String,
    pub left_tool: String,
    pub right_tool: String,
    pub left_hand: PersistedHandState,
    pub right_hand: PersistedHandState,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedHandState {
    pub graphic: PersistedGraphic,
    pub color: PersistedPaintColor,
    pub weight_index: i64,
    /// Current equipped tool's size, retained for snapshots from before
    /// per-tool sizes and as a backwards-compatible selected-tool value.
    pub brush_size: i32,
    /// Per-tool sizes keyed by stable `PaintTool::id()`. Unknown tool ids
    /// are ignored when restoring so future snapshots stay compatible.
    #[serde(default)]
    pub brush_sizes: BTreeMap<String, i32>,
    #[serde(default)]
    pub fill_connectivity: String,
    #[serde(default)]
    pub fill_3d: bool,
    #[serde(default)]
    pub pick_opposite_hand: bool,
    #[serde(default)]
    pub picker_detail: bool,
    /// Detailer's add/erase direction. An absent legacy value restores the
    /// additive default.
    #[serde(default)]
    pub detailer_mode: String,
    /// Detailer's cross-weight resolution is the default. A custom default
    /// preserves that behavior for snapshots saved before this field.
    #[serde(default = "default_detailer_multi_weight")]
    pub detailer_multi_weight: bool,
    /// Detailer color-blend toggle (J 2026-12-06): nearest-indexed-color
    /// snap when true, raw ratio-blended color when false.
    #[serde(default)]
    pub detailer_indexed_color: bool,
    /// The shared stroke/fill authoring-source pair (lasso + vector): which
    /// hand's live content each channel authors from. JSON values: "left"/
    /// "right" name the source hand, "none" skips the channel entirely, and
    /// an absent field (legacy snapshots) keeps the acting hand's own
    /// content — lasso's today-behavior (J 2026-11-09).
    #[serde(default)]
    pub stroke_source: Option<String>,
    #[serde(default)]
    pub fill_source: Option<String>,
    pub edit_channels: PersistedChannelMask,
    pub select_channels: PersistedChannelMask,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedChannelMask {
    pub graphic: bool,
    pub color: bool,
    pub weight: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PersistedPaintColor {
    FlatRgb {
        red: u8,
        green: u8,
        blue: u8,
    },
    Material {
        #[serde(alias = "material")]
        asset_file: String,
    },
    Slots {
        a: PersistedPaintColorSlot,
        b: PersistedPaintColorSlot,
        c: PersistedPaintColorSlot,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PersistedPaintColorSlot {
    FlatRgb { red: u8, green: u8, blue: u8 },
    Material { asset_file: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PersistedGraphic {
    None,
    Glyph {
        glyph: char,
    },
    Sprite {
        atlas_relative_path: String,
    },
    /// The hand's full sided declaration, serialized inline.
    Sided {
        declaration: String,
    },
}

fn default_render_scale_percent() -> u8 {
    100
}

fn default_detailer_multi_weight() -> bool {
    true
}

fn detailer_mode_id(mode: DetailerMode) -> &'static str {
    match mode {
        DetailerMode::Additive => "add",
        DetailerMode::Subtractive => "erase",
    }
}

fn detailer_mode_from_id(id: &str) -> DetailerMode {
    match id {
        "erase" => DetailerMode::Subtractive,
        _ => DetailerMode::Additive,
    }
}

impl PersistedPainterUiState {
    pub fn from_runtime(
        drawing_space_wheel_mode: DrawingSpaceWheelMode,
        selection_mode: SelectionMode,
        command_bar: &CommandBar,
        active_layer_id: Option<&str>,
        current_breath: u32,
        render_scale_percent: u8,
        tool_state: &ToolState,
        tool_presets: &[ToolPreset],
    ) -> Self {
        Self {
            drawing_space_wheel_mode: wheel_mode_name(drawing_space_wheel_mode).to_string(),
            selection_mode: selection_mode_name(selection_mode).to_string(),
            command_bar: command_bar.persisted_state(),
            active_layer_id: active_layer_id.map(str::to_string),
            current_breath,
            render_scale_percent: render_scale_percent.clamp(25, 100),
            tool_state: PersistedToolState::from_runtime(tool_state),
            tool_presets: tool_presets.to_vec(),
        }
    }

    pub fn apply_to_runtime(
        &self,
        drawing_space_wheel_mode: &mut DrawingSpaceWheelMode,
        selection_mode: &mut SelectionMode,
        command_bar: &mut CommandBar,
        tool_state: &mut ToolState,
    ) {
        if let Some(mode) = wheel_mode_from_name(&self.drawing_space_wheel_mode) {
            *drawing_space_wheel_mode = mode;
        }
        if let Some(mode) = selection_mode_from_name(&self.selection_mode) {
            *selection_mode = mode;
        }
        command_bar.apply_persisted_state(&self.command_bar);
        self.tool_state.apply_to_runtime(tool_state);
    }
}

impl PersistedToolState {
    pub fn from_runtime(tool_state: &ToolState) -> Self {
        Self {
            active_hand: hand_name(tool_state.active_hand).to_string(),
            left_tool: tool_name(tool_state.left_tool).to_string(),
            right_tool: tool_name(tool_state.right_tool).to_string(),
            left_hand: PersistedHandState::from_runtime(&tool_state.left_hand, PaintHand::Left),
            right_hand: PersistedHandState::from_runtime(&tool_state.right_hand, PaintHand::Right),
        }
    }

    pub fn apply_to_runtime(&self, tool_state: &mut ToolState) {
        if let Some(hand) = hand_from_name(&self.active_hand) {
            tool_state.active_hand = hand;
        }
        if let Some(tool) = tool_from_name(&self.left_tool) {
            tool_state.left_tool = tool;
        }
        if let Some(tool) = tool_from_name(&self.right_tool) {
            tool_state.right_tool = tool;
        }
        self.left_hand.apply_to_runtime(
            &mut tool_state.left_hand,
            PaintHand::Left,
            tool_state.left_tool,
        );
        self.right_hand.apply_to_runtime(
            &mut tool_state.right_hand,
            PaintHand::Right,
            tool_state.right_tool,
        );
    }
}

impl PersistedHandState {
    pub fn from_runtime(hand: &HandState, own: PaintHand) -> Self {
        Self {
            graphic: PersistedGraphic::from_runtime(&hand.graphic),
            color: PersistedPaintColor::from_runtime(&hand.color),
            weight_index: hand.weight_index,
            brush_size: hand.brush_size,
            brush_sizes: hand.brush_sizes.clone(),
            fill_connectivity: hand.fill_connectivity.id().to_string(),
            fill_3d: hand.fill_3d,
            pick_opposite_hand: hand.pick_opposite_hand,
            picker_detail: hand.picker_detail,
            detailer_mode: detailer_mode_id(hand.detailer_mode).to_string(),
            detailer_multi_weight: hand.detailer_multi_weight,
            detailer_indexed_color: hand.detailer_indexed_color,
            stroke_source: Some(hand_source_json(hand.stroke_source, own).to_string()),
            fill_source: Some(hand_source_json(hand.fill_source, own).to_string()),
            edit_channels: PersistedChannelMask::from_mask(hand.edit_channels),
            select_channels: PersistedChannelMask::from_mask(hand.select_channels),
            target: target_name(hand.target).to_string(),
        }
    }

    pub fn apply_to_runtime(&self, hand: &mut HandState, own: PaintHand, equipped_tool: PaintTool) {
        hand.graphic = self.graphic.to_runtime();
        hand.color = self.color.to_runtime();
        hand.weight_index = self.weight_index.clamp(0, 3);
        hand.brush_sizes = self
            .brush_sizes
            .iter()
            .filter(|(id, _)| PaintTool::from_id(id).is_some())
            .map(|(id, size)| {
                (
                    id.clone(),
                    (*size).clamp(1, crate::tool_state::MAX_BRUSH_SIZE),
                )
            })
            .collect();
        // A pre-per-tool snapshot had one shared size. Seed every known tool
        // with it once, preserving its old behavior before future edits split
        // the values independently.
        if hand.brush_sizes.is_empty() {
            for tool in PaintTool::all() {
                hand.brush_sizes.insert(
                    tool.id().to_string(),
                    self.brush_size.clamp(1, crate::tool_state::MAX_BRUSH_SIZE),
                );
            }
        }
        hand.brush_size = self.brush_size.clamp(1, crate::tool_state::MAX_BRUSH_SIZE);
        hand.brush_sizes
            .insert(equipped_tool.id().to_string(), hand.brush_size);
        hand.fill_connectivity =
            FillConnectivity::from_id(&self.fill_connectivity).unwrap_or_default();
        hand.fill_3d = self.fill_3d;
        hand.pick_opposite_hand = self.pick_opposite_hand;
        hand.picker_detail = self.picker_detail;
        hand.detailer_mode = detailer_mode_from_id(&self.detailer_mode);
        hand.detailer_multi_weight = self.detailer_multi_weight;
        hand.detailer_indexed_color = self.detailer_indexed_color;
        hand.stroke_source = hand_source_runtime(self.stroke_source.as_deref(), own);
        hand.fill_source = hand_source_runtime(self.fill_source.as_deref(), own);
        hand.edit_channels = self.edit_channels.to_mask();
        hand.select_channels = self.select_channels.to_mask();
        if let Some(target) = target_from_name(&self.target) {
            hand.target = target;
        }
    }
}

impl PersistedChannelMask {
    fn from_mask(mask: ChannelMask) -> Self {
        Self {
            graphic: mask.graphic,
            color: mask.color,
            weight: mask.weight,
        }
    }

    fn to_mask(&self) -> ChannelMask {
        ChannelMask {
            graphic: self.graphic,
            color: self.color,
            weight: self.weight,
        }
    }
}

impl PersistedPaintColor {
    fn from_runtime(color: &PaintColor) -> Self {
        match color {
            PaintColor::FlatRgb(red, green, blue) => Self::FlatRgb {
                red: *red,
                green: *green,
                blue: *blue,
            },
            PaintColor::Material { asset_file } => Self::Material {
                asset_file: asset_file.clone(),
            },
            PaintColor::Slots { a, b, c } => Self::Slots {
                a: PersistedPaintColorSlot::from_runtime(a),
                b: PersistedPaintColorSlot::from_runtime(b),
                c: PersistedPaintColorSlot::from_runtime(c),
            },
        }
    }

    fn to_runtime(&self) -> PaintColor {
        match self {
            Self::FlatRgb { red, green, blue } => PaintColor::flat_rgb(*red, *green, *blue),
            Self::Material { asset_file } => PaintColor::material_asset(asset_file),
            Self::Slots { a, b, c } => {
                PaintColor::slots(a.to_runtime(), b.to_runtime(), c.to_runtime())
            }
        }
    }
}

impl PersistedPaintColorSlot {
    fn from_runtime(slot: &PaintColorSlot) -> Self {
        match slot {
            PaintColorSlot::FlatRgb(red, green, blue) => Self::FlatRgb {
                red: *red,
                green: *green,
                blue: *blue,
            },
            PaintColorSlot::Material { asset_file } => Self::Material {
                asset_file: asset_file.clone(),
            },
        }
    }

    fn to_runtime(&self) -> PaintColorSlot {
        match self {
            Self::FlatRgb { red, green, blue } => PaintColor::flat_slot(*red, *green, *blue),
            Self::Material { asset_file } => PaintColor::material_slot(asset_file),
        }
    }
}

impl PersistedGraphic {
    fn from_runtime(graphic: &CellGraphic) -> Self {
        match graphic {
            CellGraphic::None => Self::None,
            CellGraphic::Glyph(glyph) => Self::Glyph { glyph: *glyph },
            CellGraphic::Sprite(sprite) => Self::Sprite {
                atlas_relative_path: sprite.atlas_relative_path().to_string_lossy().into_owned(),
            },
            // Sided hands carry their full declaration inline so session
            // state restores without an asset root.
            CellGraphic::Sided(sided) => Self::Sided {
                declaration: thaum_renderer_domain::sided_declaration_json(sided),
            },
        }
    }

    fn to_runtime(&self) -> CellGraphic {
        match self {
            Self::None => CellGraphic::None,
            Self::Glyph { glyph } => CellGraphic::Glyph(*glyph),
            Self::Sprite {
                atlas_relative_path,
            } => CellGraphic::Sprite(SpriteGraphic::new(atlas_relative_path)),
            Self::Sided { declaration } => {
                thaum_renderer_domain::parse_sided_declaration(declaration)
                    .map(CellGraphic::Sided)
                    // A malformed declaration degrades to an empty hand rather than
                    // failing session restore; the text stays in the state file.
                    .unwrap_or(CellGraphic::None)
            }
        }
    }
}

fn wheel_mode_name(mode: DrawingSpaceWheelMode) -> &'static str {
    match mode {
        DrawingSpaceWheelMode::Pan => "pan",
        DrawingSpaceWheelMode::Depth => "depth",
        DrawingSpaceWheelMode::Time => "time",
    }
}

fn wheel_mode_from_name(name: &str) -> Option<DrawingSpaceWheelMode> {
    match name {
        "pan" => Some(DrawingSpaceWheelMode::Pan),
        "depth" => Some(DrawingSpaceWheelMode::Depth),
        "time" => Some(DrawingSpaceWheelMode::Time),
        _ => None,
    }
}

fn selection_mode_name(mode: SelectionMode) -> &'static str {
    match mode {
        SelectionMode::Replace => "replace",
        SelectionMode::Additive => "additive",
        SelectionMode::Subtract => "subtract",
        SelectionMode::Intersect => "intersect",
    }
}

fn selection_mode_from_name(name: &str) -> Option<SelectionMode> {
    match name {
        "replace" => Some(SelectionMode::Replace),
        "additive" => Some(SelectionMode::Additive),
        "subtract" => Some(SelectionMode::Subtract),
        "intersect" => Some(SelectionMode::Intersect),
        _ => None,
    }
}

fn hand_name(hand: PaintHand) -> &'static str {
    match hand {
        PaintHand::Left => "left",
        PaintHand::Right => "right",
    }
}

fn hand_from_name(name: &str) -> Option<PaintHand> {
    match name {
        "left" => Some(PaintHand::Left),
        "right" => Some(PaintHand::Right),
        _ => None,
    }
}

fn tool_name(tool: PaintTool) -> &'static str {
    // Persistence names are the tool's stable registration id.
    tool.id()
}

fn tool_from_name(name: &str) -> Option<PaintTool> {
    PaintTool::from_id(name)
}

fn target_name(target: PaintTarget) -> &'static str {
    match target {
        PaintTarget::Image => "image",
        PaintTarget::Selection => "selection",
    }
}

fn target_from_name(name: &str) -> Option<PaintTarget> {
    match name {
        "image" => Some(PaintTarget::Image),
        "selection" => Some(PaintTarget::Selection),
        _ => None,
    }
}

/// The stroke/fill authoring-source hand (J 2026-11-09): the runtime value
/// is `Option<PaintHand>`; the JSON shape adds "none" (skip the channel)
/// and uses an absent field for the acting hand's own content (legacy
/// snapshots keep lasso's today-behavior).
fn hand_source_name(source: PaintHand) -> &'static str {
    match source {
        PaintHand::Left => "left",
        PaintHand::Right => "right",
    }
}

fn hand_source_json(source: Option<PaintHand>, own: PaintHand) -> &'static str {
    match source {
        None => "none",
        Some(source) if source == own => "self",
        Some(source) => hand_source_name(source),
    }
}

fn hand_source_runtime(json: Option<&str>, own: PaintHand) -> Option<PaintHand> {
    match json {
        None | Some("self") => Some(own),
        Some("none") => None,
        Some("left") => Some(PaintHand::Left),
        Some("right") => Some(PaintHand::Right),
        _ => Some(own),
    }
}

// --- session-state file IO and projection -----------------------------------

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use thaum_renderer_domain::{
    Camera, CameraRoll, CameraSwing, CellPoint, ParallaxProfile, PerspectiveProfile, WorldPoint,
};

pub fn painter_session_state_path(artifacts_root: &Path, user_id: &str) -> PathBuf {
    artifacts_root
        .join("user-session-state")
        .join(format!("{user_id}.json"))
}

/// Same reset-to-default rule as the boot loader: an unreadable or
/// unparsable session state file is discarded, not an error (J 2026-10-11).
pub fn load_painter_user_session_state(path: &Path) -> Result<Option<PainterUserSessionState>> {
    if !path.exists() {
        return Ok(None);
    }
    let loaded = fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
    if loaded.is_none() {
        let _ = fs::remove_file(path);
    }
    Ok(loaded)
}

pub fn save_painter_user_session_state(path: &Path, state: &PainterUserSessionState) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create painter user session state directory {}",
                parent.display()
            )
        })?;
    }
    let text = serde_json::to_string_pretty(state)
        .context("failed to serialize painter user session state")?;
    fs::write(path, text).with_context(|| {
        format!(
            "failed to write painter user session state at {}",
            path.display()
        )
    })
}

/// The painter's default camera: the tuned Linux-boot view captured as the
/// shared default. Module default rects are HUD-space and tuned against this
/// camera, so a fresh boot (no user session state) reproduces the intended
/// layout.
pub fn painter_default_camera() -> Camera {
    let mut camera = Camera::default();
    camera.focus_target = WorldPoint { x: 26, y: -1, z: 4 };
    camera.swing = CameraSwing::PosZ;
    camera.roll = CameraRoll::Deg180;
    camera.visible_plane_radius = 24;
    camera.zoom = 0.152_587_89;
    camera.hud_pan_offset = CellPoint { x: 7, y: -7, z: 0 };
    camera.perspective = PerspectiveProfile {
        scale_strength: 0.0,
        position_strength: 0.0,
        near_floor_fraction: 0.0,
    };
    camera.parallax = ParallaxProfile {
        enabled: false,
        strength: 0.0,
        offset: [0.0, 0.0],
    };
    camera.layer_visualizer.mode = LayerVisualizerMode::On;
    camera
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DrawingSpaceWheelMode, SelectionMode, ToolState};
    use thaum_renderer_domain::{CellFacing, SideGraphic, SidedGraphic};

    const STICK_DECLARATION: &str = r#"{
        "format": "thaum-sided-declaration",
        "version": 1,
        "sides": {
            "pos-z": { "glyph": "\u2503" },
            "pos-y": { "glyph": "\u25aa" }
        }
    }"#;

    fn stick_graphic() -> CellGraphic {
        CellGraphic::Sided(
            thaum_renderer_domain::parse_sided_declaration(STICK_DECLARATION).unwrap(),
        )
    }

    #[test]
    fn sided_hand_graphics_round_trip_through_persisted_state() {
        let persisted = PersistedGraphic::from_runtime(&stick_graphic());
        let json = serde_json::to_string(&persisted).unwrap();
        let decoded: PersistedGraphic = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.to_runtime(), stick_graphic());
    }

    use thaum_renderer_domain::{
        Camera, CommandBar, ControlsProfile, PersistedRendererUiSessionState, UiColorPreset,
        UiLayoutPreset, UiPalette,
    };

    fn sample_painter_state(render_scale_percent: u8) -> PersistedPainterUiState {
        let command_bar = CommandBar::new("bar", UiPalette::default());
        PersistedPainterUiState::from_runtime(
            DrawingSpaceWheelMode::Pan,
            SelectionMode::Replace,
            &command_bar,
            Some("layer-1"),
            12,
            render_scale_percent,
            &ToolState::default(),
            &[],
        )
    }

    #[test]
    fn render_scale_percent_clamps_to_the_user_range() {
        assert_eq!(sample_painter_state(100).render_scale_percent, 100);
        assert_eq!(sample_painter_state(55).render_scale_percent, 55);
        assert_eq!(sample_painter_state(0).render_scale_percent, 25);
        assert_eq!(sample_painter_state(255).render_scale_percent, 100);
    }

    #[test]
    fn render_scale_percent_survives_a_serde_round_trip() {
        let state = sample_painter_state(50);
        let text = serde_json::to_string(&state).expect("serialize");
        let restored: PersistedPainterUiState = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(restored.render_scale_percent, 50);
    }

    #[test]
    fn snapshots_from_before_the_quality_scale_default_to_100_percent() {
        let state = sample_painter_state(50);
        let mut value = serde_json::to_value(&state).expect("serialize");
        value
            .as_object_mut()
            .expect("painter state is an object")
            .remove("render_scale_percent");
        let restored: PersistedPainterUiState =
            serde_json::from_value(value).expect("deserialize legacy snapshot");
        assert_eq!(restored.render_scale_percent, 100);
    }

    #[test]
    fn snapshots_from_before_tool_presets_default_to_an_empty_list() {
        let state = sample_painter_state(50);
        let mut value = serde_json::to_value(&state).expect("serialize");
        value
            .as_object_mut()
            .expect("painter state is an object")
            .remove("tool_presets");
        let restored: PersistedPainterUiState =
            serde_json::from_value(value).expect("deserialize legacy snapshot");
        assert!(restored.tool_presets.is_empty());
    }

    #[test]
    fn tool_presets_survive_a_session_state_round_trip() {
        let mut state = sample_painter_state(50);
        state.tool_presets = crate::tool_presets::starter_presets();
        let text = serde_json::to_string(&state).expect("serialize");
        let restored: PersistedPainterUiState = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(restored.tool_presets, state.tool_presets);
    }

    #[test]
    fn renderer_preset_libraries_remain_user_session_only_and_round_trip() {
        let palette = UiPalette::default();
        let mut renderer =
            PersistedRendererUiSessionState::new(Camera::default(), Vec::new(), &palette);
        assert!(renderer.initialize_preset_library(
            vec![UiLayoutPreset::capture(
                "layout",
                Camera::default(),
                Vec::new()
            )],
            vec![UiColorPreset::parchment()],
        ));
        let session = PainterUserSessionState {
            schema_version: 1,
            app_id: "thaum-painter".to_string(),
            user_id: "u".to_string(),
            workspace_id: "default".to_string(),
            renderer,
            painter: sample_painter_state(100),
            controls_profile: ControlsProfile::new(),
            session_display_name: None,
        };

        let restored: PainterUserSessionState = serde_json::from_str(
            &serde_json::to_string(&session).expect("serialize painter user session"),
        )
        .expect("deserialize painter user session");
        assert_eq!(
            restored.renderer.layout_presets,
            session.renderer.layout_presets
        );
        assert_eq!(
            restored.renderer.color_presets,
            session.renderer.color_presets
        );
        assert!(restored.renderer.preset_library_initialized);
    }

    #[test]
    fn stroke_and_fill_sources_survive_a_session_state_round_trip() {
        let mut tool_state = ToolState::default();
        tool_state.set_stroke_source_for_hand(PaintHand::Left, Some(PaintHand::Right));
        tool_state.set_fill_source_for_hand(PaintHand::Left, None);
        tool_state.set_stroke_source_for_hand(PaintHand::Right, None);
        tool_state.set_fill_source_for_hand(PaintHand::Right, Some(PaintHand::Left));

        let persisted = PersistedToolState::from_runtime(&tool_state);
        let text = serde_json::to_string(&persisted).expect("serialize");
        let restored: PersistedToolState = serde_json::from_str(&text).expect("deserialize");
        let mut runtime = ToolState::default();
        restored.apply_to_runtime(&mut runtime);

        assert_eq!(
            runtime.left_hand.stroke_source,
            Some(PaintHand::Right),
            "cross-hand source survives"
        );
        assert_eq!(
            runtime.left_hand.fill_source, None,
            "explicit skip survives"
        );
        assert_eq!(runtime.right_hand.stroke_source, None);
        assert_eq!(runtime.right_hand.fill_source, Some(PaintHand::Left));
    }

    #[test]
    fn detailer_modes_survive_session_state_and_legacy_defaults_stay_compatible() {
        let mut tool_state = ToolState::default();
        tool_state.set_detailer_mode_for_hand(PaintHand::Left, DetailerMode::Subtractive);
        tool_state.set_detailer_multi_weight_for_hand(PaintHand::Left, false);
        tool_state.set_detailer_indexed_color_for_hand(PaintHand::Left, true);
        let persisted = PersistedToolState::from_runtime(&tool_state);
        let text = serde_json::to_string(&persisted).expect("serialize");
        let restored: PersistedToolState = serde_json::from_str(&text).expect("deserialize");
        let mut runtime = ToolState::default();
        restored.apply_to_runtime(&mut runtime);
        assert_eq!(runtime.left_hand.detailer_mode, DetailerMode::Subtractive);
        assert!(!runtime.left_hand.detailer_multi_weight);
        assert!(runtime.left_hand.detailer_indexed_color);
        assert!(runtime.right_hand.detailer_multi_weight);
        assert!(!runtime.right_hand.detailer_indexed_color);

        let mut legacy = serde_json::to_value(&persisted).expect("serialize legacy fixture");
        let hand = legacy
            .get_mut("left_hand")
            .and_then(|hand| hand.as_object_mut())
            .expect("left hand object");
        hand.remove("detailer_mode");
        hand.remove("detailer_indexed_color");
        hand.remove("detailer_multi_weight");
        let restored: PersistedToolState = serde_json::from_value(legacy).expect("deserialize");
        let mut runtime = ToolState::default();
        restored.apply_to_runtime(&mut runtime);
        assert_eq!(runtime.left_hand.detailer_mode, DetailerMode::Additive);
        assert!(runtime.left_hand.detailer_multi_weight);
        assert!(
            !runtime.left_hand.detailer_indexed_color,
            "snapshots from before this property retain free blend mode"
        );
    }

    #[test]
    fn painter_default_camera_uses_the_release_flat_view_and_layer_visualizer() {
        let camera = painter_default_camera();
        assert_eq!(camera.perspective.scale_strength, 0.0);
        assert_eq!(camera.perspective.position_strength, 0.0);
        assert_eq!(camera.perspective.near_floor_fraction, 0.0);
        assert!(!camera.parallax.enabled);
        assert_eq!(camera.parallax.strength, 0.0);
        assert_eq!(camera.layer_visualizer.mode, LayerVisualizerMode::On);
    }

    #[test]
    fn per_tool_brush_sizes_survive_session_state_and_legacy_shared_sizes_expand() {
        let mut tool_state = ToolState::default();
        tool_state.set_brush_size_for_hand(PaintHand::Left, 4);
        tool_state.set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        tool_state.set_brush_size_for_hand(PaintHand::Left, 45);
        let persisted = PersistedToolState::from_runtime(&tool_state);
        let text = serde_json::to_string(&persisted).expect("serialize");
        let restored: PersistedToolState = serde_json::from_str(&text).expect("deserialize");
        let mut runtime = ToolState::default();
        restored.apply_to_runtime(&mut runtime);
        assert_eq!(runtime.brush_size_for_hand(PaintHand::Left), 45);
        runtime.set_tool_for_hand(PaintHand::Left, PaintTool::Brush);
        assert_eq!(runtime.brush_size_for_hand(PaintHand::Left), 4);

        let mut legacy = serde_json::to_value(&persisted).expect("serialize legacy fixture");
        legacy
            .get_mut("left_hand")
            .and_then(|hand| hand.as_object_mut())
            .expect("left hand object")
            .remove("brush_sizes");
        let restored: PersistedToolState = serde_json::from_value(legacy).expect("deserialize");
        let mut runtime = ToolState::default();
        restored.apply_to_runtime(&mut runtime);
        runtime.set_tool_for_hand(PaintHand::Left, PaintTool::Brush);
        assert_eq!(runtime.brush_size_for_hand(PaintHand::Left), 45);
    }

    #[test]
    fn snapshots_from_before_stroke_fill_sources_default_to_self_sourced() {
        let mut tool_state = ToolState::default();
        tool_state.set_stroke_source_for_hand(PaintHand::Left, Some(PaintHand::Right));
        let persisted = PersistedToolState::from_runtime(&tool_state);
        let mut value = serde_json::to_value(&persisted).expect("serialize");
        // A pre-vector-tool snapshot carries neither field.
        let hands = value
            .get_mut("left_hand")
            .and_then(|hand| hand.as_object_mut())
            .expect("left hand object");
        hands.remove("stroke_source");
        hands.remove("fill_source");
        let restored: PersistedToolState = serde_json::from_value(value).expect("deserialize");
        let mut runtime = ToolState::default();
        restored.apply_to_runtime(&mut runtime);

        assert_eq!(
            runtime.left_hand.stroke_source,
            Some(PaintHand::Left),
            "absent field keeps the acting hand's own content"
        );
        assert_eq!(runtime.left_hand.fill_source, Some(PaintHand::Left));
        assert_eq!(runtime.right_hand.stroke_source, Some(PaintHand::Right));
    }

    #[test]
    fn an_unparsable_session_state_resets_to_the_default() {
        let unique = format!(
            "thaum-painter-user-session-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let path = std::env::temp_dir().join(format!("{unique}.json"));
        fs::write(&path, "{ not valid json").unwrap();

        // The load succeeds with no state instead of erroring, and the
        // stale file is removed so the next save writes a clean default.
        assert!(load_painter_user_session_state(&path).unwrap().is_none());
        assert!(!path.exists(), "stale file is removed");

        let _ = fs::remove_file(&path);
    }
}
