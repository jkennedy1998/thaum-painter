//! Painter module wiring: the one place that assembles the app's module
//! registry. The event loop consumes shared handles (tool state, selection,
//! layers panel, number-field edit) and never touches registration order.

use std::cell::RefCell;
use std::rc::Rc;

use thaum_painter_domain::{
    DisplayProfileModule, GraphicPickerModule, HandSettingsModule, LayersPanelModule,
    LayersPanelState, MaterialPickerModule, PaintCanvasBoundsModule, PaintColorBlockModule,
    PaintColorPickerModule, PaintTool, PainterSelection, SessionPanelModule, SessionPanelState,
    SharedDocumentDisplayProfile, ToolDef, ToolPreset, ToolPresetsModule, ToolState, ToolboxModule,
};
use thaum_renderer_domain::{
    conflicting_actions, effective_bindings, format_raw_input, list_available_glyph_spriteset_ids,
    list_available_typeface_ids, ActionBindingMap, CameraDepthLink, CameraLayersLink,
    CameraPerspectiveModule, CameraZoomLink, ControlsPanelModule, ControlsProfile,
    LayerVisualizerProfile, ModuleRect, ModuleRegistry, NumberFieldEdit, ParallaxProfile,
    PersistedCameraUiState, PersistedModuleUiState, PerspectiveProfile, RenderQualityProfile,
    UiColorPreset, UiCustomizationModule, UiLayoutPreset, UiPalette,
};

/// Bridge between the renderer-generic UI panel and Painter's live camera /
/// module registry. Painter refreshes `snapshot` each frame and drains an
/// apply request itself, so the generic panel never borrows the registry.
#[derive(Default)]
pub(crate) struct UiLayoutPresetBridge {
    pub snapshot: Option<UiLayoutPreset>,
    pub pending_apply: Option<UiLayoutPreset>,
}

/// Registers every painter module and returns the registry. Shared handles
/// are created by the caller so the event loop and the modules both hold
/// them; this function only wires them into their panels.
#[allow(clippy::too_many_arguments)] // wiring fn: every handle is a distinct live session object
pub(crate) fn build_painter_modules(
    tool_state: &Rc<RefCell<ToolState>>,
    selection: &Rc<RefCell<PainterSelection>>,
    number_edit: &Rc<RefCell<Option<NumberFieldEdit>>>,
    palette_color_entry: &Rc<RefCell<Option<thaum_painter_domain::ColorEntryEdit>>>,
    layers_panel_state: &Rc<RefCell<LayersPanelState>>,
    paint_canvas_viewport: &Rc<RefCell<ModuleRect>>,
    drawing_space_wheel_mode: &Rc<RefCell<thaum_painter_domain::DrawingSpaceWheelMode>>,
    controls_profile: &Rc<RefCell<ControlsProfile>>,
    effective_painter_bindings: &Rc<RefCell<ActionBindingMap>>,
    painter_bindings: &ActionBindingMap,
    ui_palette: &UiPalette,
    camera_perspective_profile: &Rc<RefCell<PerspectiveProfile>>,
    camera_parallax_profile: &Rc<RefCell<ParallaxProfile>>,
    camera_layer_visualizer_profile: &Rc<RefCell<LayerVisualizerProfile>>,
    camera_depth_link: &Rc<CameraDepthLink>,
    camera_layers_link: &Rc<CameraLayersLink>,
    camera_zoom_link: &Rc<CameraZoomLink>,
    render_quality_profile: &Rc<RefCell<RenderQualityProfile>>,
    session_panel_state: &Rc<RefCell<SessionPanelState>>,
    asset_root: &std::path::Path,
    tool_presets: &Rc<RefCell<Vec<ToolPreset>>>,
    picker_breath: &Rc<std::cell::Cell<i32>>,
    drawing_space_background: &Rc<RefCell<Option<[u8; 3]>>>,
    display_profile: &Rc<RefCell<SharedDocumentDisplayProfile>>,
    layout_presets: &Rc<RefCell<Vec<UiLayoutPreset>>>,
    color_presets: &Rc<RefCell<Vec<UiColorPreset>>>,
    layout_bridge: &Rc<RefCell<UiLayoutPresetBridge>>,
) -> ModuleRegistry {
    let mut modules = ModuleRegistry::new();
    modules.register(Box::new(
        ToolboxModule::new(
            "painter_toolbox",
            ModuleRect {
                x0: -6,
                y0: -1,
                x1: 12,
                y1: 5,
            },
            tool_state.clone(),
            thaum_painter_domain::painter_tools::all()
                .iter()
                .filter_map(|descriptor| {
                    Some(ToolDef {
                        tool: PaintTool::from_id(descriptor.id)?,
                        icon: descriptor.icon,
                        label: descriptor.label,
                        description: descriptor.description,
                    })
                })
                .collect(),
        )
        .with_palette(ui_palette.clone()),
    ));
    modules.register(Box::new(
        ToolPresetsModule::new(
            "painter_tool_presets",
            // Below the toolbox in the left rail; 17 content rows hold the
            // SAVE row, the capture toggles, and the starter presets.
            ModuleRect {
                x0: -41,
                y0: 36,
                x1: -26,
                y1: 56,
            },
            tool_state.clone(),
            tool_presets.clone(),
        )
        .with_palette(ui_palette.clone()),
    ));
    modules.register(Box::new(PaintColorPickerModule::new(
        "painter_color_picker",
        ModuleRect {
            x0: 13,
            y0: -8,
            x1: 29,
            y1: 0,
        },
        tool_state.clone(),
        ui_palette.clone(),
        palette_color_entry.clone(),
    )));
    modules.register(Box::new(PaintColorBlockModule::new(
        "painter_color_block",
        ModuleRect {
            x0: 13,
            y0: -21,
            x1: 31,
            y1: -10,
        },
        tool_state.clone(),
        ui_palette.clone(),
    )));
    modules.register(Box::new(
        MaterialPickerModule::new(
            "painter_material_picker",
            ModuleRect {
                x0: 32,
                y0: -21,
                x1: 48,
                y1: -10,
            },
            tool_state.clone(),
        )
        .with_palette(ui_palette.clone()),
    ));
    modules.register(Box::new(
        GraphicPickerModule::new(
            "painter_graphic_picker",
            ModuleRect {
                x0: 31,
                y0: -8,
                x1: 70,
                y1: 28,
            },
            tool_state.clone(),
        )
        .with_palette(ui_palette.clone())
        .with_sided_options(thaum_painter_domain::load_sided_options(asset_root))
        .with_breath_clock(picker_breath.clone()),
    ));
    modules.register(Box::new(
        HandSettingsModule::new(
            "painter_hand_settings",
            ModuleRect {
                x0: 13,
                y0: 2,
                x1: 43,
                // 14 tall: content 11 = 8 visible property rows + the 3
                // reserved hand-preview block rows.
                y1: 16,
            },
            tool_state.clone(),
            selection.clone(),
            number_edit.clone(),
        )
        .with_palette(ui_palette.clone()),
    ));
    modules.register(Box::new(
        PaintCanvasBoundsModule::new(
            "paint_canvas_bounds",
            paint_canvas_viewport.clone(),
            drawing_space_wheel_mode.clone(),
            ui_palette.clone(),
        )
        .with_background(drawing_space_background.clone(), tool_state.clone()),
    ));
    modules.register(Box::new(
        LayersPanelModule::new(
            "painter_layers_panel",
            ModuleRect {
                x0: 25,
                y0: -24,
                x1: 70,
                y1: -3,
            },
            layers_panel_state.clone(),
        )
        .with_palette(ui_palette.clone()),
    ));
    modules.register(Box::new(
        SessionPanelModule::new(
            "painter_session_panel",
            ModuleRect {
                x0: 38,
                y0: -21,
                x1: 62,
                y1: -4,
            },
            session_panel_state.clone(),
        )
        .with_palette(ui_palette.clone()),
    ));
    modules.register(Box::new(
        CameraPerspectiveModule::new(
            "painter_camera_perspective",
            // Right column, below the UI panel; tucks under the graphic
            // picker's toggle region when that one is shown.
            ModuleRect {
                x0: 46,
                y0: 14,
                x1: 70,
                // 13 tall: content 10 = the 9 rows (scale/position/floor/
                // parallax/str/depth/layers/zoom/quality) plus the bottom hint row.
                y1: 27,
            },
            camera_perspective_profile.clone(),
            camera_parallax_profile.clone(),
            camera_layer_visualizer_profile.clone(),
            camera_depth_link.clone(),
            camera_layers_link.clone(),
            camera_zoom_link.clone(),
        )
        // The shared responsive palette (J 2026-09-12): without this the panel
        // kept its own UiPalette::default() and read as the one off-palette
        // module on screen — chrome and rows never followed the shared UI palette.
        .with_palette(ui_palette.clone())
        .with_render_quality(render_quality_profile.clone()),
    ));
    modules.register(Box::new(
        UiCustomizationModule::new(
            "painter_ui_customization",
            ModuleRect {
                x0: 44,
                y0: 2,
                x1: 70,
                y1: 21,
            },
            ui_palette.clone(),
            {
                let tool_state = tool_state.clone();
                move || {
                    let rgb = tool_state.borrow().left_hand.color.preview_rgb();
                    [rgb.0, rgb.1, rgb.2]
                }
            },
            {
                let tool_state = tool_state.clone();
                move || {
                    let rgb = tool_state.borrow().right_hand.color.preview_rgb();
                    [rgb.0, rgb.1, rgb.2]
                }
            },
        )
        .with_preset_libraries(
            layout_presets.clone(),
            color_presets.clone(),
            {
                let layout_bridge = layout_bridge.clone();
                move || {
                    layout_bridge
                        .borrow()
                        .snapshot
                        .clone()
                        .expect("Painter publishes a UI layout snapshot before UI input")
                }
            },
            {
                let layout_bridge = layout_bridge.clone();
                move |preset| {
                    layout_bridge.borrow_mut().pending_apply = Some(preset.clone());
                }
            },
        ),
    ));
    modules.register(Box::new(
        DisplayProfileModule::new(
            "painter_display_profile",
            ModuleRect {
                x0: 63,
                y0: -6,
                x1: 80,
                y1: 2,
            },
            display_profile.clone(),
            list_available_typeface_ids(asset_root),
            list_available_glyph_spriteset_ids(asset_root),
            number_edit.clone(),
        )
        .with_palette(ui_palette.clone()),
    ));
    modules.register(Box::new(ControlsPanelModule::new(
        "painter_controls_panel",
        ModuleRect {
            x0: 4,
            y0: 13,
            x1: 44,
            y1: 47,
        },
        ui_palette.clone(),
        crate::painter_control_rows(),
        {
            let effective = effective_painter_bindings.clone();
            move |action| {
                effective
                    .borrow()
                    .bindings_for(action)
                    .first()
                    .map(format_raw_input)
                    .unwrap_or_else(|| "unbound".to_string())
            }
        },
        {
            let effective = effective_painter_bindings.clone();
            move |action| {
                conflicting_actions(&effective.borrow(), action)
                    .iter()
                    .filter_map(|other| {
                        effective
                            .borrow()
                            .bindings_for(other)
                            .first()
                            .map(format_raw_input)
                    })
                    .collect()
            }
        },
        {
            let profile = controls_profile.clone();
            let effective = effective_painter_bindings.clone();
            let defaults = painter_bindings.clone();
            move |action, binding| {
                profile.borrow_mut().set_override(action, binding);
                *effective.borrow_mut() = effective_bindings(&defaults, &profile.borrow());
            }
        },
    )));
    // Fresh-boot layout: when no user session state exists, every module
    // starts at the tuned default layout. Named layout presets will become
    // the only user-facing layout switching surface.
    modules.apply_persisted_ui_state(&default_module_layout());
    modules
}

/// The painter's default module layout: J's own layout from his live
/// Windows build (captured from the persisting user-session state on
/// 2026-12-11), so a fresh user boots into the balanced workspace J
/// paints in. Rects are HUD-space;
/// silence (seamless chrome) defaults to off; hidden flags match J's
/// live panel visibility (color picker open beside the color block,
/// material/session/ui-customization/display/controls closed). It is a
/// fresh-boot fallback, not a user-facing reset target.
pub(crate) fn default_module_layout() -> Vec<PersistedModuleUiState> {
    fn at(
        module_id: &str,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        hidden: bool,
    ) -> PersistedModuleUiState {
        PersistedModuleUiState::new(module_id, ModuleRect { x0, y0, x1, y1 }, false, hidden)
    }
    vec![
        at("painter_toolbox", -68, 0, -42, 13, false),
        at("painter_tool_presets", -68, 14, -42, 24, false),
        at("painter_color_picker", 8, -7, 23, 2, false),
        at("painter_color_block", 24, 3, 52, 24, false),
        at("painter_material_picker", 17, -1, 36, 13, true),
        at("painter_graphic_picker", 8, 3, 23, 24, false),
        at("painter_hand_settings", -68, -21, -42, -1, false),
        at("paint_canvas_bounds", -41, -21, 7, 24, false),
        at("painter_layers_panel", 8, -21, 52, -8, false),
        at("painter_session_panel", 38, -21, 62, -4, true),
        at("painter_camera_perspective", 24, -7, 52, 2, false),
        at("painter_ui_customization", 37, 6, 62, 19, true),
        at("painter_display_profile", 63, -6, 80, 2, true),
        at("painter_controls_panel", 8, 14, 36, 34, true),
    ]
}

/// The UI panel's authored size for the starter layouts: wide enough for the
/// longest section label, tall enough that its three sections fit every
/// current entry plus all seven roles without scrolling (content 20 =
/// 3 headings + 2 save rows + 4 presets + 4 schemes + 7 roles).
const UI_PANEL_WIDTH: i32 = 25;
const UI_PANEL_HEIGHT: i32 = 23;

/// The UI panel always rides open in the starter layouts (J 2026-12-11),
/// placed to the right of every open module and top-aligned with the
/// topmost open one. HUD y grows downward, so the top edge is the smallest
/// y0; the two-cell gap keeps the panel clear of the rightmost content.
/// The panel may start partly outside the standard view; that is intended.
pub(crate) fn ui_panel_rect_for(modules: &[PersistedModuleUiState]) -> ModuleRect {
    let mut visible = modules.iter().filter(|module| !module.is_hidden);
    let (mut right, mut top) = (i32::MIN, i32::MAX);
    for module in visible.by_ref() {
        right = right.max(module.rect.x1);
        top = top.min(module.rect.y0);
    }
    if right == i32::MIN {
        right = 0;
        top = 0;
    }
    ModuleRect {
        x0: right + 2,
        y0: top,
        x1: right + 2 + UI_PANEL_WIDTH,
        y1: top + UI_PANEL_HEIGHT,
    }
}

/// J-authored starter layouts captured from the supplied Painter session
/// states. They belong to Painter because module ids and desired first-run
/// views are application-specific, even though `UiLayoutPreset` is generic.
pub(crate) fn starter_layout_presets() -> Vec<UiLayoutPreset> {
    fn camera(
        focus_target: [i32; 3],
        visible_plane_radius: i32,
        zoom: f32,
        hud_pan_offset: [i32; 2],
        layer_visualizer_mode: &str,
    ) -> PersistedCameraUiState {
        PersistedCameraUiState {
            position: [0, 0, 0],
            focus_target,
            swing: "PosZ".to_string(),
            roll: "Deg180".to_string(),
            projection_mode: "Perspective".to_string(),
            visible_plane_radius,
            visible_plane_depth_offset: 0,
            zoom,
            hud_pan_offset,
            perspective_scale_strength: 0.0,
            perspective_position_strength: 0.0,
            perspective_near_floor_fraction: 0.0,
            parallax_enabled: false,
            parallax_strength: 0.15,
            layer_visualizer_mode: layer_visualizer_mode.to_string(),
        }
    }

    fn modules(entries: &[(&str, [i32; 4], bool)]) -> Vec<PersistedModuleUiState> {
        entries
            .iter()
            .map(|(id, [x0, y0, x1, y1], hidden)| {
                PersistedModuleUiState::new(
                    *id,
                    ModuleRect {
                        x0: *x0,
                        y0: *y0,
                        x1: *x1,
                        y1: *y1,
                    },
                    false,
                    *hidden,
                )
            })
            .collect()
    }

    // Each starter layout carries the UI panel open, positioned from its own
    // open modules rather than a hand-copied rect.
    fn preset(
        name: &str,
        cam: PersistedCameraUiState,
        entries: &[(&str, [i32; 4], bool)],
    ) -> UiLayoutPreset {
        let mut list = modules(entries);
        list.push(PersistedModuleUiState::new(
            "painter_ui_customization",
            ui_panel_rect_for(&list),
            false,
            false,
        ));
        UiLayoutPreset::new(name, cam, list)
    }

    vec![
        preset(
            "Grand",
            camera([31, 8, 6], 26, 0.152_587_89, [12, 1], "Delta"),
            &[
                ("painter_material_picker", [17, -1, 36, 13], true),
                ("painter_session_panel", [38, -21, 62, -4], true),
                ("painter_display_profile", [63, -6, 80, 2], true),
                ("painter_hand_settings", [-93, -15, -65, 5], false),
                ("painter_tool_presets", [-93, 20, -65, 30], false),
                ("painter_layers_panel", [22, -28, 69, -8], false),
                ("painter_graphic_picker", [40, -7, 69, 8], false),
                ("painter_color_picker", [22, -7, 39, 8], false),
                ("paint_canvas_bounds", [-64, -28, 21, 30], false),
                ("painter_toolbox", [-93, 6, -82, 19], false),
                ("painter_camera_perspective", [-81, 6, -65, 19], false),
                ("painter_color_block", [22, 9, 69, 30], false),
                ("painter_controls_panel", [-93, -28, -65, -16], false),
            ],
        ),
        preset(
            "Large",
            camera([20, 2, 0], 24, 0.190_734_86, [10, 0], "On"),
            &[
                ("painter_toolbox", [-68, 0, -42, 13], false),
                ("painter_tool_presets", [-68, 14, -42, 24], false),
                ("painter_color_picker", [8, -7, 23, 2], false),
                ("painter_color_block", [24, 3, 52, 24], false),
                ("painter_material_picker", [17, -1, 36, 13], true),
                ("painter_graphic_picker", [8, 3, 23, 24], false),
                ("painter_hand_settings", [-68, -21, -42, -1], false),
                ("paint_canvas_bounds", [-41, -21, 7, 24], false),
                ("painter_layers_panel", [8, -21, 52, -8], false),
                ("painter_session_panel", [38, -21, 62, -4], true),
                ("painter_camera_perspective", [24, -7, 52, 2], false),
                ("painter_display_profile", [63, -6, 80, 2], true),
                ("painter_controls_panel", [8, 14, 36, 34], true),
            ],
        ),
        preset(
            "Mid",
            camera([48, -3, 6], 26, 0.238_418_58, [29, -10], "Delta"),
            &[
                ("painter_toolbox", [-81, 6, -65, 19], false),
                ("painter_tool_presets", [-81, 20, -65, 30], false),
                ("painter_color_picker", [22, -7, 39, 8], true),
                ("painter_material_picker", [17, -1, 36, 13], true),
                ("painter_session_panel", [38, -21, 62, -4], true),
                ("painter_camera_perspective", [-81, -5, -65, 5], false),
                ("painter_display_profile", [63, -6, 80, 2], true),
                ("painter_controls_panel", [-93, -28, -65, -16], true),
                ("painter_layers_panel", [-23, 19, 21, 30], false),
                ("painter_hand_settings", [-23, -5, 1, 18], false),
                ("paint_canvas_bounds", [-64, -5, -24, 30], false),
                ("painter_color_block", [2, 5, 21, 18], false),
                ("painter_graphic_picker", [2, -5, 21, 4], false),
            ],
        ),
        preset(
            "Mini",
            camera([52, -2, 6], 26, 0.298_023_22, [39, -5], "Delta"),
            &[
                ("painter_color_picker", [22, -7, 39, 8], true),
                ("painter_material_picker", [17, -1, 36, 13], true),
                ("painter_session_panel", [38, -21, 62, -4], true),
                ("painter_camera_perspective", [-81, -5, -65, 5], true),
                ("painter_display_profile", [63, -6, 80, 2], true),
                ("painter_controls_panel", [-93, -28, -65, -16], true),
                ("painter_tool_presets", [-81, 9, -65, 21], false),
                ("paint_canvas_bounds", [-64, 6, -34, 21], false),
                ("painter_hand_settings", [-64, -6, -34, 5], false),
                ("painter_toolbox", [-81, -6, -65, 8], false),
                ("painter_graphic_picker", [-15, -6, 3, 9], false),
                ("painter_color_block", [-33, -6, -16, 9], false),
                ("painter_layers_panel", [-33, 10, 3, 21], false),
            ],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_layout_starts_the_color_palette_open() {
        // J's 2026-12-11 layout keeps the palette open above the graphic
        // picker, beside the color block.
        let palette = default_module_layout()
            .into_iter()
            .find(|state| state.module_id == "painter_color_picker")
            .expect("the color palette belongs in the default layout");

        assert!(!palette.is_hidden);
    }

    #[test]
    fn default_layout_starts_display_and_ui_closed() {
        let layout = default_module_layout();
        for module_id in ["painter_display_profile", "painter_ui_customization"] {
            assert!(
                layout
                    .iter()
                    .find(|state| state.module_id == module_id)
                    .expect("the release-default module belongs in the layout")
                    .is_hidden,
                "{module_id} starts closed"
            );
        }
    }

    #[test]
    fn authored_starter_layouts_preserve_the_four_named_views() {
        let presets = starter_layout_presets();
        assert_eq!(
            presets
                .iter()
                .map(|preset| preset.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Grand", "Large", "Mid", "Mini"]
        );
        assert_eq!(
            presets
                .iter()
                .map(|preset| preset.camera.zoom)
                .collect::<Vec<_>>(),
            vec![0.152_587_89, 0.190_734_86, 0.238_418_58, 0.298_023_22]
        );
        // The UI panel rides open in every starter layout, so each view shows
        // one more panel than its authored capture.
        assert_eq!(
            presets
                .iter()
                .map(|preset| preset
                    .modules
                    .iter()
                    .filter(|module| !module.is_hidden)
                    .count())
                .collect::<Vec<_>>(),
            vec![11, 10, 9, 8]
        );
        assert!(presets.iter().all(|preset| preset.modules.len() == 14
            && preset.modules.iter().all(|module| !module.is_seamless)));
    }

    #[test]
    fn the_ui_panel_rides_open_top_right_of_each_starter_layout() {
        for preset in starter_layout_presets() {
            let ui = preset
                .modules
                .iter()
                .find(|module| module.module_id == "painter_ui_customization")
                .expect("every starter layout carries the UI panel");
            assert!(!ui.is_hidden, "{} keeps UI open", preset.name);

            let open = preset
                .modules
                .iter()
                .filter(|module| {
                    !module.is_hidden && module.module_id != "painter_ui_customization"
                })
                .collect::<Vec<_>>();
            assert!(!open.is_empty());
            let rightmost = open.iter().map(|module| module.rect.x1).max().unwrap();
            let topmost = open.iter().map(|module| module.rect.y0).min().unwrap();

            // Right of every open module with a two-cell gap, top-aligned
            // with the topmost open module (HUD y grows downward).
            assert_eq!(ui.rect.x0, rightmost + 2, "{} x0", preset.name);
            assert_eq!(ui.rect.y0, topmost, "{} y0", preset.name);
            assert!(
                open.iter().all(|module| module.rect.x1 < ui.rect.x0
                    || module.rect.y1 < ui.rect.y0
                    || module.rect.y0 > ui.rect.y1),
                "{} UI panel overlaps an open module",
                preset.name
            );
        }
    }

    #[test]
    fn the_ui_panel_is_tall_enough_to_fit_every_current_section_entry() {
        // Content 20 rows = 3 headings + 2 save rows + 4 starter layouts +
        // 4 starter schemes + 7 roles, so nothing scrolls on first run.
        let presets = starter_layout_presets();
        let ui = presets[0]
            .modules
            .iter()
            .find(|module| module.module_id == "painter_ui_customization")
            .expect("UI panel present");
        assert_eq!(ui.rect.x1 - ui.rect.x0, UI_PANEL_WIDTH);
        assert_eq!(ui.rect.y1 - ui.rect.y0, UI_PANEL_HEIGHT);
    }
}
