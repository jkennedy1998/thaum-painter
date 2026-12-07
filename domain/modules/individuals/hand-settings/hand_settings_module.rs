use std::{cell::RefCell, rc::Rc};

use thaum_renderer_domain::{
    title_hotspot, Cell, CellGraphic, CellGroup, CellGroupIntakeBehavior, CellPoint, CellWeight,
    GizmoBar, GizmoClickOutcome, GizmoKind, GizmoState, Hotspot, Module, ModulePointerButton,
    ModulePointerEvent, ModuleRect, NumberFieldEdit, PanelChrome, PersistedModuleUiState,
    PropertyHit, PropertyMatrixColumn, PropertyMatrixSide, PropertyRow, PropertyRows, ScrollState,
    Scrollbar, ScrollbarSpan, UiPalette, WorldPoint,
};

use crate::{
    fill::FillConnectivity,
    selection_state::{PainterSelection, SelectionMode},
    tool_state::{
        DetailerMode, HandState, PaintChannel, PaintHand, PaintTarget, PaintTool, ToolState,
    },
};

/// Rows reserved at the top of the content area for the two 3x3 hand
/// preview blocks (one per hand).
const HAND_BLOCK_ROWS: i32 = 3;

fn format_graphic(graphic: &CellGraphic) -> String {
    match graphic {
        CellGraphic::None => "none".into(),
        CellGraphic::Glyph(glyph) => glyph.to_string(),
        CellGraphic::Sprite(sprite) => format!("spr:{}", sprite.atlas_relative_path().display()),
        CellGraphic::Sided(_) => "sided".into(),
    }
}
pub struct HandSettingsModule {
    id: String,
    rect: ModuleRect,
    tool_state: Rc<RefCell<ToolState>>,
    selection: Rc<RefCell<PainterSelection>>,
    /// In-place number-field edit driven through the host's typing seam
    /// (shared with the entrypoint, which routes the keys and applies the
    /// committed value).
    number_edit: Rc<RefCell<Option<NumberFieldEdit>>>,
    palette: UiPalette,
    gizmos: GizmoBar,
    gizmo_state: GizmoState,
    /// Row scroll over the property rows; the panel crops rows that do not
    /// fit, so scrolling is how tucked-away tool rows become reachable.
    scroll: ScrollState,
    /// Vertical scrollbar over the property rows, overlaid on the rightmost
    /// content column; drag state lives here, geometry re-synced on every
    /// pointer/wheel event so panel resizes keep it honest.
    scrollbar: Scrollbar,
    hidden: bool,
}

impl HandSettingsModule {
    pub fn new(
        id: impl Into<String>,
        rect: ModuleRect,
        tool_state: Rc<RefCell<ToolState>>,
        selection: Rc<RefCell<PainterSelection>>,
        number_edit: Rc<RefCell<Option<NumberFieldEdit>>>,
    ) -> Self {
        let mut panel = Self {
            id: id.into(),
            rect,
            tool_state,
            selection,
            number_edit,
            palette: UiPalette::default(),
            gizmos: GizmoBar::standard(),
            gizmo_state: GizmoState::new(),
            scroll: ScrollState::new(),
            scrollbar: Scrollbar::new(ScrollbarSpan::Vertical {
                x: 0,
                top: 0,
                bottom: 0,
            }),
            hidden: false,
        };
        panel.scrollbar.set_span(panel.scrollbar_span());
        panel
    }

    pub fn with_palette(mut self, palette: UiPalette) -> Self {
        self.palette = palette;
        self
    }

    fn tool_label(tool: PaintTool) -> &'static str {
        crate::painter_tools::require_by_id(tool.id()).label
    }

    fn build_rows(&self) -> Vec<PropertyRow> {
        let state = self.tool_state.borrow();
        let left = state.left_hand.clone();
        let right = state.right_hand.clone();

        let mut weight_columns = Vec::new();
        for weight in 0..=3 {
            let mut column = PropertyMatrixColumn::new(weight.to_string(), weight.to_string());
            column.left_value = left.weight_index == weight;
            column.right_value = right.weight_index == weight;
            weight_columns.push(column);
        }

        let mut select_columns = Vec::new();
        for (id, label, channel) in [
            ("graphic", "GFX", PaintChannel::Graphic),
            ("color", "COL", PaintChannel::Color),
            ("weight", "WGT", PaintChannel::Weight),
        ] {
            let mut column = PropertyMatrixColumn::new(id, label);
            column.left_value = left.select_channels.is_enabled(channel);
            column.right_value = right.select_channels.is_enabled(channel);
            select_columns.push(column);
        }

        let mut edit_columns = Vec::new();
        for (id, label, channel) in [
            ("graphic", "GFX", PaintChannel::Graphic),
            ("color", "COL", PaintChannel::Color),
            ("weight", "WGT", PaintChannel::Weight),
        ] {
            let mut column = PropertyMatrixColumn::new(id, label);
            column.left_value = left.edit_channels.is_enabled(channel);
            column.right_value = right.edit_channels.is_enabled(channel);
            edit_columns.push(column);
        }

        let mut target_columns = Vec::new();
        let mut selection = PropertyMatrixColumn::new("selection", "select");
        selection.left_value = left.target == PaintTarget::Selection;
        selection.right_value = right.target == PaintTarget::Selection;
        target_columns.push(selection);
        let mut image = PropertyMatrixColumn::new("image", "image");
        image.left_value = left.target == PaintTarget::Image;
        image.right_value = right.target == PaintTarget::Image;
        target_columns.push(image);

        let selection_mode = self.selection.borrow().mode();

        let mut mode_columns = Vec::new();
        for (id, label, mode) in [
            ("replace", "rep", SelectionMode::Replace),
            ("add", "add", SelectionMode::Additive),
            ("sub", "sub", SelectionMode::Subtract),
            ("mul", "mul", SelectionMode::Intersect),
        ] {
            let mut column = PropertyMatrixColumn::new(id, label);
            column.left_value = selection_mode == mode;
            column.right_value = selection_mode == mode;
            mode_columns.push(column);
        }

        let mut brush_size_columns = Vec::new();
        // Keep the familiar fast picks, then expose two lean unbounded nudges
        // on this same row. ToolState remembers the chosen size per tool and
        // Detailer accepts large programmatic values too, so no Detailer-only
        // UI or 1..=5 ceiling leaks into the shared size affordance.
        for size in 1..=5 {
            let mut column = PropertyMatrixColumn::new(size.to_string(), size.to_string());
            column.left_value = left.brush_size == size;
            column.right_value = right.brush_size == size;
            column.left_enabled = Self::hand_declares_row(&state, PaintHand::Left, "brush_size");
            column.right_enabled = Self::hand_declares_row(&state, PaintHand::Right, "brush_size");
            brush_size_columns.push(column);
        }
        for (id, label) in [("decrease", "-"), ("increase", "+")] {
            let mut column = PropertyMatrixColumn::new(id, label);
            column.left_enabled = Self::hand_declares_row(&state, PaintHand::Left, "brush_size");
            column.right_enabled = Self::hand_declares_row(&state, PaintHand::Right, "brush_size");
            brush_size_columns.push(column);
        }

        let mut fill_connectivity_columns = Vec::new();
        for (id, label, value) in [
            ("adj", "adj", FillConnectivity::Adjacent),
            ("diag", "diag", FillConnectivity::Diagonal),
            ("all", "all", FillConnectivity::All),
        ] {
            let mut column = PropertyMatrixColumn::new(id, label);
            column.left_value = left.fill_connectivity == value;
            column.right_value = right.fill_connectivity == value;
            column.left_enabled =
                Self::hand_declares_row(&state, PaintHand::Left, "fill_connectivity");
            column.right_enabled =
                Self::hand_declares_row(&state, PaintHand::Right, "fill_connectivity");
            fill_connectivity_columns.push(column);
        }

        let mut fill_3d_columns = Vec::new();
        for (id, label, value) in [("off", "off", false), ("on", "on", true)] {
            let mut column = PropertyMatrixColumn::new(id, label);
            column.left_value = left.fill_3d == value;
            column.right_value = right.fill_3d == value;
            column.left_enabled = Self::hand_declares_row(&state, PaintHand::Left, "fill_3d");
            column.right_enabled = Self::hand_declares_row(&state, PaintHand::Right, "fill_3d");
            fill_3d_columns.push(column);
        }

        // The shared stroke/fill authoring-source pair (lasso + vector): a
        // tri-state Left/None/Right row per channel — the hand's shape
        // authors from the named hand's live content, or leaves existing
        // cells untouched on None (J 2026-11-09).
        let stroke_fill_columns = |row: &str, source: fn(&HandState) -> Option<PaintHand>| {
            let mut columns = Vec::new();
            for (id, label, value) in [
                ("left", "L", Some(PaintHand::Left)),
                ("none", "—", None),
                ("right", "R", Some(PaintHand::Right)),
            ] {
                let mut column = PropertyMatrixColumn::new(id, label);
                column.left_value = source(&left) == value;
                column.right_value = source(&right) == value;
                column.left_enabled = Self::hand_declares_row(&state, PaintHand::Left, row);
                column.right_enabled = Self::hand_declares_row(&state, PaintHand::Right, row);
                columns.push(column);
            }
            columns
        };
        let stroke_columns = stroke_fill_columns("stroke", |hand| hand.stroke_source);
        let fill_columns = stroke_fill_columns("fill", |hand| hand.fill_source);

        let mut picker_opp_columns = Vec::new();
        for (id, label, value) in [("self", "self", false), ("opp", "opp", true)] {
            let mut column = PropertyMatrixColumn::new(id, label);
            column.left_value = left.pick_opposite_hand == value;
            column.right_value = right.pick_opposite_hand == value;
            column.left_enabled =
                Self::hand_declares_row(&state, PaintHand::Left, "picker_opposite_hand");
            column.right_enabled =
                Self::hand_declares_row(&state, PaintHand::Right, "picker_opposite_hand");
            picker_opp_columns.push(column);
        }

        let mut picker_detail_columns = Vec::new();
        for (id, label, value) in [("layer", "layer", false), ("view", "view", true)] {
            let mut column = PropertyMatrixColumn::new(id, label);
            column.left_value = left.picker_detail == value;
            column.right_value = right.picker_detail == value;
            column.left_enabled = Self::hand_declares_row(&state, PaintHand::Left, "picker_detail");
            column.right_enabled =
                Self::hand_declares_row(&state, PaintHand::Right, "picker_detail");
            picker_detail_columns.push(column);
        }

        let mut detailer_mode_columns = Vec::new();
        for (id, label, mode) in [
            ("add", "add", DetailerMode::Additive),
            ("erase", "erase", DetailerMode::Subtractive),
        ] {
            let mut column = PropertyMatrixColumn::new(id, label);
            column.left_value = left.detailer_mode == mode;
            column.right_value = right.detailer_mode == mode;
            column.left_enabled = Self::hand_declares_row(&state, PaintHand::Left, "detailer_mode");
            column.right_enabled =
                Self::hand_declares_row(&state, PaintHand::Right, "detailer_mode");
            detailer_mode_columns.push(column);
        }

        let mut multi_weight_columns = Vec::new();
        for (id, label, value) in [("one", "one", false), ("multi", "multi", true)] {
            let mut column = PropertyMatrixColumn::new(id, label);
            column.left_value = left.detailer_multi_weight == value;
            column.right_value = right.detailer_multi_weight == value;
            column.left_enabled = Self::hand_declares_row(&state, PaintHand::Left, "multi_weight");
            column.right_enabled =
                Self::hand_declares_row(&state, PaintHand::Right, "multi_weight");
            multi_weight_columns.push(column);
        }

        let mut detailer_color_columns = Vec::new();
        for (id, label, indexed) in [("free", "free", false), ("indexed", "indexed", true)] {
            let mut column = PropertyMatrixColumn::new(id, label);
            column.left_value = left.detailer_indexed_color == indexed;
            column.right_value = right.detailer_indexed_color == indexed;
            column.left_enabled =
                Self::hand_declares_row(&state, PaintHand::Left, "detailer_indexed_color");
            column.right_enabled =
                Self::hand_declares_row(&state, PaintHand::Right, "detailer_indexed_color");
            detailer_color_columns.push(column);
        }

        let char_step = state.text_options.char_step;
        let enter_step = state.text_options.enter_step;

        // Tools, graphics and colors are not rows: the hand preview blocks
        // drawn at the top of the panel carry that state visually.
        let mut rows = vec![
            PropertyRow::Matrix {
                id: "weight".into(),
                label: "weight".into(),
                columns: weight_columns,
                token_width: 2,
            },
            PropertyRow::Matrix {
                id: "select".into(),
                label: "Select".into(),
                columns: select_columns,
                token_width: 4,
            },
            PropertyRow::Matrix {
                id: "edit".into(),
                label: "Edit".into(),
                columns: edit_columns,
                token_width: 4,
            },
            PropertyRow::Matrix {
                id: "target".into(),
                label: "target".into(),
                columns: target_columns,
                token_width: 7,
            },
            PropertyRow::Matrix {
                id: "selection_mode".into(),
                label: "mode".into(),
                columns: mode_columns,
                token_width: 4,
            },
        ];

        // Tool rows only appear when either equipped hand's tool declares
        // them, so the panel stays thin as tools gain properties.
        if Self::tool_row_used(&state, "brush_size") {
            rows.push(PropertyRow::Matrix {
                id: "brush_size".into(),
                label: "size".into(),
                columns: brush_size_columns,
                token_width: 2,
            });
        }
        if Self::tool_row_used(&state, "fill_connectivity") {
            rows.push(PropertyRow::Matrix {
                id: "fill_connectivity".into(),
                label: "fill".into(),
                columns: fill_connectivity_columns,
                token_width: 4,
            });
        }
        // The 3d toggle rides every depth-capable tool: fill picks through
        // depth layers, lasso repeats its region per depth layer (J 2026-10-10).
        if Self::tool_row_used(&state, "fill_3d") {
            rows.push(PropertyRow::Matrix {
                id: "fill_3d".into(),
                label: "3d".into(),
                columns: fill_3d_columns,
                token_width: 4,
            });
        }
        // The shared stroke/fill authoring-source pair, lasso + vector only
        // (J 2026-11-09): lasso declares fill_3d before them, vector only
        // these two plus size.
        if Self::tool_row_used(&state, "stroke") {
            rows.push(PropertyRow::Matrix {
                id: "stroke".into(),
                label: "stroke".into(),
                columns: stroke_columns,
                token_width: 4,
            });
        }
        if Self::tool_row_used(&state, "fill") {
            rows.push(PropertyRow::Matrix {
                id: "fill".into(),
                label: "fill".into(),
                columns: fill_columns,
                token_width: 4,
            });
        }
        // Picker target hand: each hand's picker toggles independently
        // whether its samples land on itself or the opposite hand.
        if Self::tool_row_used(&state, "picker_opposite_hand") {
            rows.push(PropertyRow::Matrix {
                id: "picker_opposite_hand".into(),
                label: "pick".into(),
                columns: picker_opp_columns,
                token_width: 4,
            });
        }
        // Picker detail selects whether each hand samples its active layer
        // or the resolved topmost visible composite.
        if Self::tool_row_used(&state, "picker_detail") {
            rows.push(PropertyRow::Matrix {
                id: "picker_detail".into(),
                label: "detail".into(),
                columns: picker_detail_columns,
                token_width: 6,
            });
        }
        // Text typing geometry: per-character and per-Enter 3D cursor steps,
        // shared across hands. Left-click a number to type a value in; scroll
        // a number to nudge it by one.
        if Self::tool_row_used(&state, "detailer_mode") {
            rows.push(PropertyRow::Matrix {
                id: "detailer_mode".into(),
                label: "detail".into(),
                columns: detailer_mode_columns,
                token_width: 6,
            });
        }
        // Detailer cross-weight toggle: with the weight channel unlocked,
        // "multi" resolves across every declared render weight and commits
        // the matching glyph's weight; "one" stays scoped to the cell's own
        // weight (J 2026-11-09).
        if Self::tool_row_used(&state, "multi_weight") {
            rows.push(PropertyRow::Matrix {
                id: "multi_weight".into(),
                label: "wt".into(),
                columns: multi_weight_columns,
                token_width: 6,
            });
        }
        // Detailer's per-hand blend mode: "free" keeps the ratio lerp and
        // "indexed" snaps it to the document palette.
        if Self::tool_row_used(&state, "detailer_indexed_color") {
            rows.push(PropertyRow::Matrix {
                id: "detailer_indexed_color".into(),
                label: "color".into(),
                columns: detailer_color_columns,
                token_width: 7,
            });
        }
        if Self::tool_row_used(&state, "text_char_step") {
            rows.push(PropertyRow::NumberRow {
                id: "text_char_step".into(),
                label: "char".into(),
                values: vec![char_step.0, char_step.1, char_step.2],
                min: -9,
                max: 9,
                editing: self.editing_for("text_char_step"),
            });
        }
        if Self::tool_row_used(&state, "text_enter_step") {
            rows.push(PropertyRow::NumberRow {
                id: "text_enter_step".into(),
                label: "enter".into(),
                values: vec![enter_step.0, enter_step.1, enter_step.2],
                min: -9,
                max: 9,
                editing: self.editing_for("text_enter_step"),
            });
        }

        rows
    }

    /// Rows that fit below the reserved hand-preview block rows; every
    /// property row is one line tall, so that is the visible row count.
    fn visible_row_count(&self) -> usize {
        let (_, content_height) = PanelChrome::content_size(self.rect);
        (content_height - HAND_BLOCK_ROWS).max(0) as usize
    }

    /// The scrolled window of rows actually drawn and hit-tested: the full
    /// row list offset by the scroll state, cropped to what fits.
    fn visible_rows(&self) -> Vec<PropertyRow> {
        let rows = self.build_rows();
        let scroll = self.scroll.offset().min(ScrollState::max_offset(
            rows.len(),
            self.visible_row_count(),
        ));
        rows.into_iter()
            .skip(scroll)
            .take(self.visible_row_count())
            .collect()
    }

    /// Where the vertical scrollbar lives this frame: the rightmost content
    /// column, spanning the property-row viewport (below the hand-preview
    /// block rows at the screen-top end).
    fn scrollbar_span(&self) -> ScrollbarSpan {
        let (content_x, content_width) = {
            let (x, _) = PanelChrome::content_origin();
            let (w, _) = PanelChrome::content_size(self.rect);
            (x, w)
        };
        ScrollbarSpan::Vertical {
            x: content_x + content_width - 1,
            top: (PropertyRows::top_row_y(self.rect) - HAND_BLOCK_ROWS)
                .max(PanelChrome::content_inset()),
            bottom: PanelChrome::content_inset(),
        }
    }

    /// Press on the bar: thumb grab or track page-jump. Returns whether the
    /// bar consumed the press.
    fn scrollbar_press(&mut self, local_x: i32, local_y: i32) -> bool {
        let content = self.build_rows().len();
        let viewport = self.visible_row_count();
        let max = ScrollState::max_offset(content, viewport);
        let mut offset = self.scroll.offset();
        let consumed = self
            .scrollbar
            .on_down(local_x, local_y, content, viewport, &mut offset);
        self.scroll.set_offset(offset, max);
        consumed
    }

    /// Pointer move during a live bar drag: re-map the grab point.
    fn scrollbar_drag(&mut self, local_x: i32, local_y: i32) -> bool {
        let content = self.build_rows().len();
        let viewport = self.visible_row_count();
        let max = ScrollState::max_offset(content, viewport);
        let mut offset = self.scroll.offset();
        let moved = self
            .scrollbar
            .on_drag(local_x, local_y, content, viewport, &mut offset);
        self.scroll.set_offset(offset, max);
        moved
    }

    fn tool_row_used(state: &ToolState, row_id: &str) -> bool {
        state.left_tool.property_row_ids().contains(&row_id)
            || state.right_tool.property_row_ids().contains(&row_id)
    }

    /// Whether ONE hand's equipped tool declares a property row — the per-hand
    /// enablement truth for tool-property matrix columns. The picker declares
    /// `brush_size` (it samples through the hand's brush-tip footprint), so
    /// its size tokens stay live while the picker is up (J 2026-09-12).
    fn hand_declares_row(state: &ToolState, hand: PaintHand, row_id: &str) -> bool {
        state
            .tool_for_hand(hand)
            .property_row_ids()
            .contains(&row_id)
    }

    fn editing_for(&self, row_id: &str) -> Option<(usize, String)> {
        self.number_edit
            .borrow()
            .as_ref()
            .filter(|edit| edit.row_id == row_id)
            .map(|edit| (edit.field, edit.buffer.clone()))
    }

    /// Whether a number-field typing session is currently open. The
    /// entrypoint reads this to route keys through the typing seam.
    pub fn number_edit_active(&self) -> bool {
        self.number_edit.borrow().is_some()
    }

    /// The active edit, for the entrypoint's key routing.
    pub fn number_edit(&self) -> Rc<RefCell<Option<NumberFieldEdit>>> {
        self.number_edit.clone()
    }

    fn apply_property_hit(&mut self, hit: PropertyHit) {
        // A number-field click begins an in-place edit; the entrypoint routes
        // the typing and applies the committed value through the tool state.
        if let PropertyHit::Number { row_id, field } = hit {
            let current = match row_id.as_str() {
                "text_char_step" => {
                    let step = self.tool_state.borrow().text_options.char_step;
                    [step.0, step.1, step.2][field.min(2)]
                }
                "text_enter_step" => {
                    let step = self.tool_state.borrow().text_options.enter_step;
                    [step.0, step.1, step.2][field.min(2)]
                }
                _ => return,
            };
            *self.number_edit.borrow_mut() = Some(NumberFieldEdit::begin(row_id, field, current));
            return;
        }
        let PropertyHit::Matrix {
            row_id,
            side,
            column_id,
        } = hit
        else {
            return;
        };
        let hand = match side {
            PropertyMatrixSide::Left => PaintHand::Left,
            PropertyMatrixSide::Right => PaintHand::Right,
        };
        let mut state = self.tool_state.borrow_mut();
        match row_id.as_str() {
            "weight" => {
                if let Ok(weight) = column_id.parse::<i64>() {
                    state.set_weight_for_hand(hand, weight);
                }
            }
            "select" => {
                if let Some(channel) = Self::channel_from_id(&column_id) {
                    state.toggle_select_channel_for_hand(hand, channel);
                }
            }
            "edit" => {
                if let Some(channel) = Self::channel_from_id(&column_id) {
                    state.toggle_edit_channel_for_hand(hand, channel);
                }
            }
            "target" => {
                let next = match column_id.as_str() {
                    "image" => PaintTarget::Image,
                    "selection" => PaintTarget::Selection,
                    _ => return,
                };
                state.set_target_for_hand(hand, next);
            }
            "selection_mode" => {
                let mode = match column_id.as_str() {
                    "replace" => SelectionMode::Replace,
                    "add" => SelectionMode::Additive,
                    "sub" => SelectionMode::Subtract,
                    "mul" => SelectionMode::Intersect,
                    _ => return,
                };
                self.selection.borrow_mut().set_mode(mode);
            }
            "brush_size" => match column_id.as_str() {
                "decrease" => {
                    let size = state.brush_size_for_hand(hand).saturating_sub(1);
                    state.set_brush_size_for_hand(hand, size);
                }
                "increase" => {
                    let size = state.brush_size_for_hand(hand).saturating_add(1);
                    state.set_brush_size_for_hand(hand, size);
                }
                _ => {
                    if let Ok(size) = column_id.parse::<i32>() {
                        state.set_brush_size_for_hand(hand, size);
                    }
                }
            },
            "fill_connectivity" => {
                let connectivity = match column_id.as_str() {
                    "adj" => FillConnectivity::Adjacent,
                    "diag" => FillConnectivity::Diagonal,
                    "all" => FillConnectivity::All,
                    _ => return,
                };
                state.set_fill_connectivity_for_hand(hand, connectivity);
            }
            "fill_3d" => {
                let fill_3d = match column_id.as_str() {
                    "off" => false,
                    "on" => true,
                    _ => return,
                };
                state.set_fill_3d_for_hand(hand, fill_3d);
            }
            "stroke" => {
                let source = match column_id.as_str() {
                    "left" => Some(PaintHand::Left),
                    "none" => None,
                    "right" => Some(PaintHand::Right),
                    _ => return,
                };
                state.set_stroke_source_for_hand(hand, source);
            }
            "fill" => {
                let source = match column_id.as_str() {
                    "left" => Some(PaintHand::Left),
                    "none" => None,
                    "right" => Some(PaintHand::Right),
                    _ => return,
                };
                state.set_fill_source_for_hand(hand, source);
            }
            "picker_opposite_hand" => {
                let pick_opposite_hand = match column_id.as_str() {
                    "self" => false,
                    "opp" => true,
                    _ => return,
                };
                state.set_pick_opposite_hand_for_hand(hand, pick_opposite_hand);
            }
            "picker_detail" => {
                let picker_detail = match column_id.as_str() {
                    "layer" => false,
                    "view" => true,
                    _ => return,
                };
                state.set_picker_detail_for_hand(hand, picker_detail);
            }
            "detailer_mode" => {
                let mode = match column_id.as_str() {
                    "add" => DetailerMode::Additive,
                    "erase" => DetailerMode::Subtractive,
                    _ => return,
                };
                state.set_detailer_mode_for_hand(hand, mode);
            }
            "multi_weight" => {
                let multi_weight = match column_id.as_str() {
                    "one" => false,
                    "multi" => true,
                    _ => return,
                };
                state.set_detailer_multi_weight_for_hand(hand, multi_weight);
            }
            "detailer_indexed_color" => {
                let indexed_color = match column_id.as_str() {
                    "free" => false,
                    "indexed" => true,
                    _ => return,
                };
                state.set_detailer_indexed_color_for_hand(hand, indexed_color);
            }
            _ => {}
        }
    }

    fn channel_from_id(id: &str) -> Option<PaintChannel> {
        match id {
            "graphic" => Some(PaintChannel::Graphic),
            "color" => Some(PaintChannel::Color),
            "weight" => Some(PaintChannel::Weight),
            _ => None,
        }
    }
}

impl Module for HandSettingsModule {
    fn id(&self) -> &str {
        &self.id
    }

    fn rect(&self) -> ModuleRect {
        self.rect
    }

    /// Tooltip hotspots: the module's gizmo bar, one hotspot per hand
    /// preview block, and one hotspot per visible property row.
    fn hotspots(&self) -> Vec<Hotspot> {
        let rows = self.visible_rows();
        let mut custom = vec![title_hotspot(
            self.rect,
            self.gizmos.title_start_x(),
            "properties module",
            "adjust the properties of a selected tool. properties are adjusted per hand for your left and right clicks. left click for adjusting the left tool, right click for adjusting the right tool.",
        )];
        let state = self.tool_state.borrow();
        let (content_x, _) = PanelChrome::content_origin();
        let block_top_y = PropertyRows::top_row_y(self.rect) - 2;
        for (label, tool, hand, block_x) in [
            ("left", state.left_tool, &state.left_hand, content_x),
            ("right", state.right_tool, &state.right_hand, content_x + 4),
        ] {
            custom.push(Hotspot::new(
                ModuleRect {
                    x0: self.rect.x0 + block_x,
                    y0: self.rect.y0 + block_top_y,
                    x1: self.rect.x0 + block_x + 2,
                    y1: self.rect.y0 + block_top_y + 2,
                },
                format!("{label} hand"),
                format!(
                    "tool {} · graphic {} · weight {} · color {}",
                    Self::tool_label(tool),
                    format_graphic(&hand.graphic),
                    hand.weight_index,
                    hand.color.label()
                ),
            ));
        }
        let property_hotspots_start = custom.len();
        custom.extend(PropertyRows::hotspots(self.rect, &rows, HAND_BLOCK_ROWS));
        // Some rows speak as a whole row, not per-token — their copy carries
        // richer per-hand truth than the generic "click a token" instruction.
        // Overriding by each row's own `id` (not `hotspot.title`, which is
        // only the display label) matters here: two different rows share
        // the label "fill" (the Fill tool's own adjacency row and the
        // shared lasso/vector fill-source row), so matching on the label
        // would wrongly apply one row's copy to the other. `rows` and the
        // hotspots `PropertyRows::hotspots` just appended share the same
        // order and skip the same rows (`Separator` emits no hotspot), so
        // zipping them walks every property-row hotspot against its id.
        let row_ids = rows.iter().filter_map(|row| match row {
            PropertyRow::Separator => None,
            PropertyRow::Matrix { id, .. }
            | PropertyRow::NumberRow { id, .. }
            | PropertyRow::ListSwitchRow { id, .. } => Some(id.as_str()),
            PropertyRow::Info { .. } => None,
        });
        for (hotspot, id) in custom[property_hotspots_start..].iter_mut().zip(row_ids) {
            let description = match id {
                "select" => Some("lock a graphic, color, or weight channel per hand for selection oriented tool use. like fill sensing adjacent tiles"),
                "edit" => Some("lock or unlock a graphic, color, or weight channel per hand for placement oriented tool use. like fill placing down the actual content"),
                "stroke" => Some("which hand's content draws the outline: left or right hand's graphic, color, and weight, or none to leave the path unpainted. lasso and vector only; renders last, so it wins over fill on the shared line"),
                "fill" => Some("which hand's content fills the shape: left or right hand's graphic, color, and weight, or none to leave it unpainted. lasso and vector only"),
                "detailer_indexed_color" => Some("free blends the touched ink toward the hand color; indexed snaps that blend to the file palette"),
                _ => None,
            };
            if let Some(description) = description {
                hotspot.description = description.to_string();
            }
        }
        self.gizmos.hotspots_with(self.rect, custom)
    }

    fn draw(&self) -> CellGroup {
        let origin = WorldPoint {
            x: self.rect.x0,
            y: self.rect.y0,
            z: 0,
        };
        let mut cells: Vec<Cell> = if self.gizmo_state.is_seamless() {
            Vec::new()
        } else {
            self.gizmo_state
                .decorate_panel_chrome(
                    PanelChrome::new(self.rect, &self.palette)
                        .with_title("PROPS")
                        .with_title_start_x(self.gizmos.title_start_x()),
                    &self.palette,
                )
                .cells()
        };
        if self.gizmo_state.should_draw_gizmo_bar() {
            cells.extend(
                self.gizmos
                    .cells(self.rect, &self.gizmo_state, &self.palette),
            );
        }
        cells.extend(PropertyRows::draw(
            self.rect,
            &self.visible_rows(),
            &self.palette,
            HAND_BLOCK_ROWS,
        ));
        // Vertical scrollbar over the property rows, drawn after them so the
        // thumb/track overwrite any row cell they sit on. Only renders when
        // the rows overflow the viewport.
        cells.extend(self.scrollbar.cells_with_span(
            self.scrollbar_span(),
            self.build_rows().len(),
            self.visible_row_count(),
            self.scroll.offset(),
            &self.palette,
            None,
            self.scrollbar.is_active(),
        ));

        let state = self.tool_state.borrow();
        let (content_x, _) = PanelChrome::content_origin();
        let block_top_y = PropertyRows::top_row_y(self.rect) - 2;

        // Two 3x3 hand preview blocks: the ring is the hand's graphic in the
        // hand's weight and color; the center is the hand letter in weight
        // two and the hand's color. This carries the tools/graphic/color
        // state visually instead of text rows.
        for (label, hand, block_x) in [
            ('L', &state.left_hand, content_x),
            ('R', &state.right_hand, content_x + 4),
        ] {
            let color = hand.color.preview_rgb();
            let color = thaum_renderer_domain::CellColor::Flat([
                color.0 as f32 / 255.0,
                color.1 as f32 / 255.0,
                color.2 as f32 / 255.0,
                1.0,
            ]);
            let ring_glyph = match &hand.graphic {
                CellGraphic::Glyph(glyph) => *glyph,
                // Sprites cannot render in one cell; a solid block signals
                // "a sprite is equipped".
                CellGraphic::Sprite(_) => '█',
                CellGraphic::None => '·',
                // A sided object is equipped; its sides pick the art.
                CellGraphic::Sided(_) => '▓',
            };
            let weight = CellWeight::from_index_clamped(hand.weight_index as i32);
            for dy in 0..3 {
                for dx in 0..3 {
                    let center = dx == 1 && dy == 1;
                    cells.push(Cell {
                        position: CellPoint {
                            x: block_x + dx,
                            y: block_top_y + dy,
                            z: 0,
                        },
                        graphic: CellGraphic::Glyph(if center { label } else { ring_glyph }),
                        color,
                        weight: if center {
                            CellWeight::from_index_clamped(2)
                        } else {
                            weight
                        },
                        ..Cell::default()
                    });
                }
            }
        }

        CellGroup::from_cells(origin, cells).with_intake_behavior(CellGroupIntakeBehavior::Flat2d)
    }

    fn on_pointer_event(&mut self, event: ModulePointerEvent) {
        self.scrollbar.set_span(self.scrollbar_span());
        match event {
            ModulePointerEvent::Click { x, y, button } => {
                if let Some(outcome) = self.gizmo_state.handle_click(&self.gizmos, self.rect, x, y)
                {
                    if outcome == GizmoClickOutcome::Gizmo(GizmoKind::Close) {
                        self.hidden = true;
                    }
                    return;
                }
                // A left press on the scrollbar is bar interaction (thumb
                // grab or track page-jump), never a property hit.
                if button == ModulePointerButton::Left
                    && self.scrollbar_press(x - self.rect.x0, y - self.rect.y0)
                {
                    return;
                }
                let rows = self.visible_rows();
                if let Some(hit) =
                    PropertyRows::hit_test(self.rect, &rows, x, y, button, HAND_BLOCK_ROWS)
                {
                    self.apply_property_hit(hit);
                }
            }
            ModulePointerEvent::Move { x, y } => {
                self.scrollbar
                    .note_pointer(x - self.rect.x0, y - self.rect.y0);
                // A live bar drag owns the pointer: follow the thumb, skip
                // the gizmo drag path entirely.
                if self.scrollbar.is_dragging() {
                    self.scrollbar_drag(x - self.rect.x0, y - self.rect.y0);
                    return;
                }
                self.gizmo_state.note_pointer(&self.gizmos, self.rect, x, y);
                if let Some(next_rect) = self.gizmo_state.drag_rect(x, y) {
                    self.rect = next_rect;
                }
            }
            ModulePointerEvent::Up { .. } => {
                self.scrollbar.on_up();
                self.gizmo_state.end_drag();
            }
            ModulePointerEvent::Enter => self.gizmo_state.set_hovered(true),
            ModulePointerEvent::Leave => {
                self.scrollbar.clear_pointer();
                self.gizmo_state.set_hovered(false);
            }
            ModulePointerEvent::Down { .. } => {}
        }
    }

    /// Scroll on a number field nudges that value by one (up = +1, down =
    /// −1), clamped to the row's range. Anywhere else, the wheel scrolls the
    /// panel's row list so cropped tool rows stay reachable.
    fn on_wheel(&mut self, x: i32, y: i32, _delta_x: f32, delta_y: f32) -> bool {
        self.scrollbar.set_span(self.scrollbar_span());
        if self.number_edit.borrow().is_some() {
            // A typing session owns the keyboard; ignore wheel while editing.
            return true;
        }
        let rows = self.visible_rows();
        if let Some((row_id, field)) =
            PropertyRows::number_field_at(self.rect, &rows, x, y, HAND_BLOCK_ROWS)
        {
            let delta = if delta_y > 0.0 {
                1
            } else if delta_y < 0.0 {
                -1
            } else {
                return true;
            };
            let axis = field.min(2);
            let mut state = self.tool_state.borrow_mut();
            return match row_id.as_str() {
                "text_char_step" => {
                    state.nudge_text_char_step(axis, delta);
                    true
                }
                "text_enter_step" => {
                    state.nudge_text_enter_step(axis, delta);
                    true
                }
                _ => false,
            };
        }
        // Not over a number field: the wheel scrolls the row list.
        let max = ScrollState::max_offset(self.build_rows().len(), self.visible_row_count());
        self.scroll.wheel(delta_y, max);
        true
    }

    fn wants_pointer_capture(&self) -> bool {
        self.gizmo_state.wants_pointer_capture() || self.scrollbar.is_dragging()
    }

    fn is_hidden(&self) -> bool {
        self.hidden
    }

    fn set_hidden(&mut self, hidden: bool) {
        self.hidden = hidden;
    }

    fn persisted_ui_state(&self) -> Option<PersistedModuleUiState> {
        Some(PersistedModuleUiState::new(
            self.id(),
            self.rect,
            self.gizmo_state.is_seamless(),
            self.hidden,
        ))
    }

    fn apply_persisted_ui_state(&mut self, state: &PersistedModuleUiState) {
        self.rect = state.rect.to_runtime();
        self.gizmo_state.set_seamless(state.is_seamless);
        self.hidden = state.is_hidden;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use thaum_renderer_domain::ModulePointerButton;

    fn rect() -> ModuleRect {
        ModuleRect {
            x0: 10,
            y0: 10,
            x1: 40,
            // 15 tall: content 12 = 9 visible property rows + the 3 reserved
            // hand-preview block rows, matching the production boot size.
            y1: 25,
        }
    }

    fn tool_state() -> Rc<RefCell<ToolState>> {
        Rc::new(RefCell::new(ToolState::default()))
    }

    fn number_edit() -> Rc<RefCell<Option<NumberFieldEdit>>> {
        Rc::new(RefCell::new(None))
    }

    fn selection() -> Rc<RefCell<PainterSelection>> {
        Rc::new(RefCell::new(PainterSelection::new(
            crate::fill::CanvasBounds {
                x0: 0,
                y0: 0,
                x1: 8,
                y1: 8,
                z: 0,
                plane_axis: crate::fill::CanvasPlaneAxis::Z,
            },
        )))
    }

    #[test]
    fn clicking_a_weight_token_assigns_that_weight_to_the_matching_hand() {
        let state = tool_state();
        let mut module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());

        module.apply_property_hit(PropertyHit::Matrix {
            row_id: "weight".into(),
            side: PropertyMatrixSide::Left,
            column_id: "3".into(),
        });

        assert_eq!(state.borrow().left_hand.weight_index, 3);
    }

    #[test]
    fn clicking_select_tokens_toggles_that_select_channel_for_the_clicked_side() {
        let state = tool_state();
        let mut module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());

        module.apply_property_hit(PropertyHit::Matrix {
            row_id: "select".into(),
            side: PropertyMatrixSide::Right,
            column_id: "color".into(),
        });

        assert!(!state.borrow().right_hand.select_channels.color);
    }

    #[test]
    fn clicking_edit_tokens_toggles_that_edit_channel_for_the_clicked_side() {
        let state = tool_state();
        let mut module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());

        module.apply_property_hit(PropertyHit::Matrix {
            row_id: "edit".into(),
            side: PropertyMatrixSide::Right,
            column_id: "color".into(),
        });

        assert!(!state.borrow().right_hand.edit_channels.color);
    }

    #[test]
    fn clicking_target_tokens_sets_that_exact_target_for_the_matching_hand() {
        let state = tool_state();
        let mut module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());

        module.apply_property_hit(PropertyHit::Matrix {
            row_id: "target".into(),
            side: PropertyMatrixSide::Left,
            column_id: "selection".into(),
        });

        assert_eq!(state.borrow().left_hand.target, PaintTarget::Selection);
    }

    #[test]
    fn clicking_selection_mode_tokens_sets_the_shared_selection_mode() {
        let state = tool_state();
        let selection = selection();
        let mut module =
            HandSettingsModule::new("hands", rect(), state, selection.clone(), number_edit());

        module.apply_property_hit(PropertyHit::Matrix {
            row_id: "selection_mode".into(),
            side: PropertyMatrixSide::Left,
            column_id: "sub".into(),
        });

        assert_eq!(selection.borrow().mode(), SelectionMode::Subtract);
    }

    #[test]
    fn clicking_brush_size_tokens_updates_only_the_matching_hand() {
        let state = tool_state();
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Brush);
        let mut module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());

        module.apply_property_hit(PropertyHit::Matrix {
            row_id: "brush_size".into(),
            side: PropertyMatrixSide::Left,
            column_id: "4".into(),
        });

        assert_eq!(state.borrow().left_hand.brush_size, 4);
        assert_eq!(state.borrow().right_hand.brush_size, 1);
    }

    #[test]
    fn brush_size_nudges_adjust_the_equipped_tools_own_size() {
        let state = tool_state();
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        let mut module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());

        for _ in 0..44 {
            module.apply_property_hit(PropertyHit::Matrix {
                row_id: "brush_size".into(),
                side: PropertyMatrixSide::Left,
                column_id: "increase".into(),
            });
        }
        assert_eq!(state.borrow().brush_size_for_hand(PaintHand::Left), 45);
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Brush);
        assert_eq!(state.borrow().brush_size_for_hand(PaintHand::Left), 1);
    }

    #[test]
    fn clicking_fill_tokens_updates_only_the_matching_hand() {
        let state = tool_state();
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Right, PaintTool::Fill);
        let mut module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());

        module.apply_property_hit(PropertyHit::Matrix {
            row_id: "fill_connectivity".into(),
            side: PropertyMatrixSide::Right,
            column_id: "all".into(),
        });

        assert_eq!(
            state.borrow().right_hand.fill_connectivity,
            FillConnectivity::All
        );
        assert_eq!(
            state.borrow().left_hand.fill_connectivity,
            FillConnectivity::Adjacent
        );

        module.apply_property_hit(PropertyHit::Matrix {
            row_id: "fill_3d".into(),
            side: PropertyMatrixSide::Right,
            column_id: "on".into(),
        });

        assert!(state.borrow().right_hand.fill_3d);
        assert!(!state.borrow().left_hand.fill_3d);
    }

    #[test]
    fn clicking_stroke_and_fill_tokens_sets_the_hand_authoring_sources() {
        let state = tool_state();
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Vector);
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Right, PaintTool::Lasso);
        let mut module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());

        module.apply_property_hit(PropertyHit::Matrix {
            row_id: "stroke".into(),
            side: PropertyMatrixSide::Left,
            column_id: "right".into(),
        });
        module.apply_property_hit(PropertyHit::Matrix {
            row_id: "fill".into(),
            side: PropertyMatrixSide::Right,
            column_id: "left".into(),
        });

        assert_eq!(
            state.borrow().left_hand.stroke_source,
            Some(PaintHand::Right),
            "left hand's stroke authors from the right hand's content"
        );
        assert_eq!(state.borrow().right_hand.fill_source, Some(PaintHand::Left));
        assert_eq!(
            state.borrow().left_hand.fill_source,
            Some(PaintHand::Left),
            "untouched hand keeps its self-sourced default"
        );
        assert_eq!(
            state.borrow().right_hand.stroke_source,
            Some(PaintHand::Right),
            "untouched hand keeps its self-sourced default"
        );

        // The None token clears the channel again.
        module.apply_property_hit(PropertyHit::Matrix {
            row_id: "stroke".into(),
            side: PropertyMatrixSide::Left,
            column_id: "none".into(),
        });
        assert_eq!(state.borrow().left_hand.stroke_source, None);
    }

    #[test]
    fn stroke_and_fill_rows_appear_for_lasso_and_vector_and_gate_per_hand() {
        let state = tool_state();
        let mut module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());

        let matrix_rows = |module: &HandSettingsModule| -> Vec<(String, Vec<(bool, bool)>)> {
            module
                .build_rows()
                .into_iter()
                .filter_map(|row| match row {
                    PropertyRow::Matrix { id, columns, .. } => Some((
                        id,
                        columns
                            .iter()
                            .map(|column| (column.left_enabled, column.right_enabled))
                            .collect(),
                    )),
                    _ => None,
                })
                .collect()
        };

        // Neither default hand holds a shape tool: both rows hide.
        let ids: Vec<String> = matrix_rows(&module).into_iter().map(|(id, _)| id).collect();
        assert!(!ids.contains(&"stroke".to_string()));
        assert!(!ids.contains(&"fill".to_string()));

        // Left hand holds the vector tool: both rows appear, but only the
        // left side's tokens are live (lasso declares them too — but the
        // right hand still holds the brush).
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Vector);
        let rows = matrix_rows(&module);
        let ids: Vec<String> = rows.iter().map(|(id, _)| id.clone()).collect();
        assert!(ids.contains(&"stroke".to_string()));
        assert!(ids.contains(&"fill".to_string()));
        for (id, enabled) in &rows {
            if id == "stroke" || id == "fill" {
                assert!(enabled[0].0, "vector hand's {id} tokens live");
                assert!(!enabled[0].1, "brush hand's {id} tokens dead");
            }
        }

        // Right hand takes the lasso: its side goes live too.
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Right, PaintTool::Lasso);
        for (id, enabled) in matrix_rows(&module) {
            if id == "stroke" || id == "fill" {
                assert!(enabled[1].0 && enabled[1].1, "both hands' {id} tokens live");
            }
        }
    }

    #[test]
    fn stroke_and_fill_tooltips_describe_the_hand_authoring_source_not_the_click_mechanics() {
        let state = tool_state();
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Vector);
        let module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());

        let hotspots = module.hotspots();
        let stroke = hotspots
            .iter()
            .find(|hotspot| hotspot.title == "stroke")
            .expect("stroke row has a hotspot");
        assert!(stroke.description.contains("outline"));
        let fill = hotspots
            .iter()
            .find(|hotspot| hotspot.title == "fill")
            .expect("fill row has a hotspot");
        assert!(fill.description.contains("fills the shape"));

        // The Fill tool's own adjacency row shares the label "fill" with the
        // stroke/fill source row above — it must keep its own generic
        // click-mechanics copy, not the source row's override (ids, not
        // display labels, must drive the override).
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Right, PaintTool::Fill);
        let module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());
        let hotspots = module.hotspots();
        let fill_connectivity = hotspots
            .iter()
            .filter(|hotspot| hotspot.title == "fill")
            .find(|hotspot| !hotspot.description.contains("fills the shape"))
            .expect("the Fill tool's own fill-connectivity row keeps its generic copy");
        assert!(fill_connectivity.description.contains("click a token"));
    }

    #[test]
    fn detailer_color_mode_is_per_hand_and_only_visible_for_detailer() {
        let state = tool_state();
        let mut module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());
        assert!(module.build_rows().into_iter().all(|row| match row {
            PropertyRow::Matrix { id, .. } => id != "detailer_indexed_color",
            _ => true,
        }));

        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Detailer);
        let color_row = module
            .build_rows()
            .into_iter()
            .find_map(|row| match row {
                PropertyRow::Matrix { id, columns, .. } if id == "detailer_indexed_color" => {
                    Some(columns)
                }
                _ => None,
            })
            .expect("the Detailer exposes its free/indexed color row");
        assert!(color_row.iter().all(|column| column.left_enabled));
        assert!(color_row.iter().all(|column| !column.right_enabled));

        module.apply_property_hit(PropertyHit::Matrix {
            row_id: "detailer_indexed_color".into(),
            side: PropertyMatrixSide::Left,
            column_id: "indexed".into(),
        });
        assert!(state.borrow().left_hand.detailer_indexed_color);
        assert!(!state.borrow().right_hand.detailer_indexed_color);
    }

    #[test]
    fn rows_only_include_tool_properties_the_equipped_tools_use() {
        let state = tool_state();
        let mut module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());

        let row_ids = |module: &HandSettingsModule| -> Vec<String> {
            module
                .build_rows()
                .into_iter()
                .filter_map(|row| match row {
                    PropertyRow::Matrix { id, .. } => Some(id),
                    _ => None,
                })
                .collect()
        };

        // Default hands: brush on both hands, with right holding CLEAR — brush size shows, fill hides.
        let default_ids = row_ids(&module);
        assert!(default_ids.contains(&"brush_size".to_string()));
        assert!(!default_ids.contains(&"fill_connectivity".to_string()));

        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Right, PaintTool::Fill);
        let mixed_ids = row_ids(&module);
        assert!(mixed_ids.contains(&"brush_size".to_string()));
        assert!(mixed_ids.contains(&"fill_connectivity".to_string()));
        assert!(mixed_ids.contains(&"fill_3d".to_string()));
        assert!(!mixed_ids.contains(&"fill_match".to_string()));

        // Standard rows stay put regardless of the equipped tools.
        assert!(mixed_ids.contains(&"weight".to_string()));
    }

    #[test]
    fn brush_size_row_stays_live_while_the_picker_is_equipped() {
        // J 2026-09-12: the picker samples through the hand's brush-tip
        // footprint, so the size row must not bar out when the picker is up.
        // The row appearing is not enough — the matrix columns carry per-side
        // enabled flags the renderer's click path consumes, and those were
        // hard-gated to the Brush tool, so the picker's size tokens rendered
        // dead and the size could only be preset before switching tools.
        let state = tool_state();
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Picker);
        let mut module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());

        let size_columns = |module: &HandSettingsModule| -> Vec<(bool, bool)> {
            module
                .build_rows()
                .into_iter()
                .filter_map(|row| match row {
                    PropertyRow::Matrix { id, columns, .. } if id == "brush_size" => Some(
                        columns
                            .iter()
                            .map(|column| (column.left_enabled, column.right_enabled))
                            .collect::<Vec<_>>(),
                    ),
                    _ => None,
                })
                .next()
                .expect("brush_size row present while the picker is equipped")
        };

        let ids: Vec<String> = module
            .build_rows()
            .into_iter()
            .filter_map(|row| match row {
                PropertyRow::Matrix { id, .. } => Some(id),
                _ => None,
            })
            .collect();
        assert!(ids.contains(&"picker_opposite_hand".to_string()));

        // Left hand has the picker (declares brush_size), right hand has the
        // default brush: BOTH sides' size tokens stay live.
        for (left_enabled, right_enabled) in size_columns(&module) {
            assert!(left_enabled, "picker hand's size token must be clickable");
            assert!(right_enabled);
        }

        // A hand whose tool does not declare the row stays dead on its side.
        // Lasso now reads the shared row too (J 2026-11-10: stroke width is
        // the shared brush size row), so Move exercises the "undeclared"
        // case here instead.
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Right, PaintTool::Move);
        for (left_enabled, right_enabled) in size_columns(&module) {
            assert!(left_enabled);
            assert!(!right_enabled, "move does not declare brush_size");
        }
    }

    #[test]
    fn picker_detail_row_switches_each_picker_hand_between_layer_and_view() {
        let state = tool_state();
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Picker);
        let mut module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());

        let columns = module
            .build_rows()
            .into_iter()
            .find_map(|row| match row {
                PropertyRow::Matrix { id, columns, .. } if id == "picker_detail" => Some(columns),
                _ => None,
            })
            .expect("picker exposes the detail row");
        assert!(columns.iter().all(|column| column.left_enabled));
        assert!(columns.iter().all(|column| !column.right_enabled));
        assert!(columns
            .iter()
            .any(|column| column.id == "layer" && column.left_value));

        module.apply_property_hit(PropertyHit::Matrix {
            row_id: "picker_detail".into(),
            side: PropertyMatrixSide::Left,
            column_id: "view".into(),
        });
        assert!(state.borrow().left_hand.picker_detail);
    }

    #[test]
    fn text_step_rows_only_appear_when_text_is_equipped() {
        let state = tool_state();
        let mut module =
            HandSettingsModule::new("hands", rect(), state.clone(), selection(), number_edit());

        let row_ids = |module: &HandSettingsModule| -> Vec<String> {
            module
                .build_rows()
                .into_iter()
                .filter_map(|row| match row {
                    PropertyRow::NumberRow { id, .. } => Some(id),
                    _ => None,
                })
                .collect()
        };

        // Brush/CLEAR hands: no text rows.
        let default_ids = row_ids(&module);
        assert!(!default_ids.contains(&"text_char_step".to_string()));
        assert!(!default_ids.contains(&"text_enter_step".to_string()));

        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Text);
        let text_ids = row_ids(&module);
        assert!(text_ids.contains(&"text_char_step".to_string()));
        assert!(text_ids.contains(&"text_enter_step".to_string()));
    }

    #[test]
    fn clicking_a_text_number_field_begins_an_in_place_edit_with_the_current_value() {
        let state = tool_state();
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Text);
        let number_edit = number_edit();
        let mut module =
            HandSettingsModule::new("hands", rect(), state, selection(), number_edit.clone());

        module.apply_property_hit(PropertyHit::Number {
            row_id: "text_char_step".into(),
            field: 1,
        });

        let edit = number_edit.borrow().clone().expect("edit began");
        assert_eq!(edit.row_id, "text_char_step");
        assert_eq!(edit.field, 1);
        // char_step starts (1, 0, 0), so field 1 edits "0".
        assert_eq!(edit.buffer, "0");
        assert!(module.number_edit_active());
    }

    // Content 9 tall -> 6 visible property rows below the 3 hand-preview
    // block rows, so the 7 text-tool rows overflow and scrolling is
    // exercised.
    fn scroll_rect() -> ModuleRect {
        ModuleRect {
            x0: 10,
            y0: 10,
            x1: 40,
            y1: 22,
        }
    }

    #[test]
    fn scrolling_a_text_number_field_nudges_that_axis_by_one() {
        let state = tool_state();
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Text);
        let mut module = HandSettingsModule::new(
            "hands",
            scroll_rect(),
            state.clone(),
            selection(),
            number_edit(),
        );

        // Locate the char row's first field through the seam, then wheel on
        // it. Rows draw one line each from the top row downward.
        let rows = module.build_rows();
        let row_index = rows
            .iter()
            .position(
                |row| matches!(row, PropertyRow::NumberRow { id, .. } if id == "text_char_step"),
            )
            .expect("text char row present");
        let (_, value_x, _) = PropertyRows::content_columns(scroll_rect());
        let field_x = scroll_rect().x0 + value_x;

        // The text rows sit below the visible window: scroll the panel down
        // until the char row is on screen (wheel off the fields scrolls).
        let visible = module.visible_row_count();
        let scroll_needed = row_index.saturating_sub(visible - 1);
        for _ in 0..scroll_needed {
            assert!(module.on_wheel(field_x, scroll_rect().y0, 0.0, -1.0));
        }
        // Rows stack downward from the first row below the hand-preview
        // blocks, one row_height each.
        let row_y = rows[scroll_needed..row_index]
            .iter()
            .map(|row| PropertyRows::row_height(row))
            .sum::<i32>();
        let field_y =
            scroll_rect().y0 + PropertyRows::top_row_y(scroll_rect()) - HAND_BLOCK_ROWS - row_y;
        assert_eq!(
            PropertyRows::number_field_at(
                scroll_rect(),
                &module.visible_rows(),
                field_x,
                field_y,
                HAND_BLOCK_ROWS,
            ),
            Some(("text_char_step".into(), 0))
        );

        module.on_wheel(field_x, field_y, 0.0, 1.0);
        assert_eq!(state.borrow().text_options.char_step, (2, 0, 0));
        module.on_wheel(field_x, field_y, 0.0, -2.0);
        assert_eq!(state.borrow().text_options.char_step, (1, 0, 0));
    }

    #[test]
    fn wheeling_off_the_fields_scrolls_cropped_tool_rows_into_view() {
        let state = tool_state();
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Text);
        let mut module = HandSettingsModule::new(
            "hands",
            scroll_rect(),
            state.clone(),
            selection(),
            number_edit(),
        );

        // Before scrolling, the cropped text rows are outside the visible
        // slice even though the full row list declares them.
        let total = module.build_rows().len();
        let visible = module.visible_row_count();
        assert!(total > visible);
        assert!(module.visible_rows().len() == visible);
        assert!(module
            .visible_rows()
            .iter()
            .all(|row| !matches!(row, PropertyRow::NumberRow { .. })));

        // Wheel down off the fields: consumed, and the char row surfaces.
        let (_, value_x, _) = PropertyRows::content_columns(scroll_rect());
        let x = scroll_rect().x0 + value_x;
        for _ in 0..(total - visible) {
            assert!(module.on_wheel(x, scroll_rect().y0, 0.0, -1.0));
        }
        assert!(module
            .visible_rows()
            .iter()
            .any(|row| matches!(row, PropertyRow::NumberRow { id, .. } if id == "text_char_step")));

        // Wheeling back up returns to the top and clamps there.
        for _ in 0..total {
            module.on_wheel(x, rect().y0, 0.0, 1.0);
        }
        assert_eq!(module.visible_rows().len(), visible);
        let first = module.build_rows().into_iter().next().expect("row");
        assert_eq!(module.visible_rows()[0], first);
    }

    #[test]
    fn clicking_the_move_gizmo_starts_requesting_pointer_capture() {
        let state = tool_state();
        let mut module =
            HandSettingsModule::new("hands", rect(), state, selection(), number_edit());

        module.on_pointer_event(ModulePointerEvent::Click {
            x: 11,
            // The move gizmo lives on the top border row.
            y: rect().y1 - 1,
            button: ModulePointerButton::Left,
        });

        assert!(module.wants_pointer_capture());
    }

    #[test]
    fn overflowing_property_rows_draw_a_draggable_vertical_scrollbar() {
        let state = tool_state();
        state
            .borrow_mut()
            .set_tool_for_hand(PaintHand::Left, PaintTool::Text);
        let mut module =
            HandSettingsModule::new("hands", scroll_rect(), state, selection(), number_edit());
        let span = module.scrollbar_span();
        assert!(module.build_rows().len() > module.visible_row_count());

        // The bar draws on its column: thumb at the screen-top end — the
        // occupied top cap keeps its own glyph, weight boosted (J).
        let group = module.draw();
        let (bar_x, bar_top, bar_bottom) = match span {
            ScrollbarSpan::Vertical { x, top, bottom } => (x, top, bottom),
            ScrollbarSpan::Horizontal { .. } => unreachable!(),
        };
        assert_eq!(
            group
                .cells
                .get(&CellPoint {
                    x: bar_x,
                    y: bar_top,
                    z: 0
                })
                .map(|cell| cell.graphic.clone()),
            Some(CellGraphic::Glyph('┳'))
        );

        // Press the thumb's top-end edge, drag to the bar's bottom end: the
        // offset lands at the max and the wheel gate stays consistent.
        let max = ScrollState::max_offset(module.build_rows().len(), module.visible_row_count());
        assert!(max > 0);
        // Span coordinates are module-local; press/drag take local coords.
        assert!(module.scrollbar_press(bar_x, bar_top));
        assert!(module.scrollbar_drag(bar_x, bar_bottom));
        assert_eq!(module.scroll.offset(), max);
        assert!(module.scrollbar_drag(bar_x, bar_top));
        assert_eq!(module.scroll.offset(), 0);
    }
}
