# thaum-painter/domain/modules/individuals/tool-presets

## purpose
Own Painter's toolbox-sibling two-hand preset panel: capture/apply painter tool state while composing the renderer's reusable named-preset-list interactions.

## owns
- Tool Presets module drawing, painter-specific rows, hotspots, and pointer routing
- SAVE capture options over painter `HAND_FIELDS`
- painter-specific left/right/middle tool-preset application
- applying generic preset-list rename/delete events to painter `ToolPreset` payloads

## does not own
- generic named-list selection, inline rename, double-click/delete, or scroll mechanics (`thaum-renderer/domain/modules/shared/preset-list/`)
- tool-preset data shape/capture/apply semantics (`domain/tool-presets/`)
- preset persistence (`domain/user-state/`)
- number-key application (orchestration)
- tool-state truth (`domain/painter-session/tool-state/`)

## children-encapsulations
- none

## contents
- `tool_presets_module.rs`
  - Painter Tool Presets module and inline interaction tests
- `contract.md`
  - boundary truth

## dependencies
- `thaum-renderer/domain/modules/shared/preset-list/`: `PresetListController`, `PresetListAction`
- `thaum-painter/domain/tool-presets/`: `ToolPreset`, `HAND_FIELDS`
- `thaum-painter/domain/painter-session/tool-state/`: `ToolState`, `PaintHand`

## exposed interfaces
- `ToolPresetsModule::new(id, rect, tool_state, presets)`
  - build Painter's tool-preset panel over shared live state handles

## interface consumers
- `thaum-painter/orchestration/build-commands/`

## artifacts
- none

## tests
- inline `tool_presets_module.rs` tests
  - light
  - validates save capture toggles, left/right/middle application, shared rename/delete delegation, hotspot coverage, and draw behavior

## data
- none

## notes
- Preset rows read top-down above SAVE so the 1-9 slot digits sit at the top; SAVE anchors below them, then the collapsed save-options line.
- Row indicators mirror the toolbox: `L`/`R`/`◆` when live hands carry the preset's tools.
