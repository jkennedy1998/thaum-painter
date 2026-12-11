# project plan — renderer UI layout + color presets

## implementation-rules
- This is the sole canonical plan for reusable renderer UI presets and the first thaum-painter integration. Update checklist state here as work lands.
- Layout and color presets are per-user session libraries. They are never painter-document data or multiplayer/shared-document state.
- A layout preset captures camera/view state plus registered singleton-module rect, seamless, and hidden state. It never captures palette colors or creates/restores repeatable instance modules.
- A color preset captures the full semantic UI palette only. It never moves modules, changes camera/view state, or edits the painter document.
- There is no RESET UI action. Switching between named Layouts and Colors happens only through the UI module's preset entries.
- Extract the preset-list interaction mechanics once, then make both the existing painter Tool Presets module and renderer UI module consume it. Do not copy row hit-testing, scrolling, rename, or double-click logic into a second module.

## status key
- `[ ]` not done
- `[+]` implemented
- `[#]` tested

## pre-implementation-note
The renderer already persists one live UI snapshot: camera, module rect/seamless/hidden state, and palette. J has now supplied four authored painter view layouts, each intentionally pairing a different camera zoom/view with the most useful reduced panel set for its screen scale: **Grand**, **Large**, **Mid**, and **Mini**. Layout state and colors must remain separate, but both need named, user-saveable preset libraries in the new renderer UI module. The same supplied states establish the named **Parchment** color preset; the renderer's original dark default becomes **Navy**. The existing painter Tool Presets panel has the desired rename/delete interaction but duplicates mechanics that should become a renderer shared seam before the new UI lists are built.

## current evidence
- **Grand** (second supplied archive): zoom `0.15258789`, 10 visible / 4 hidden singleton panels, Delta visualizer.
- **Large** (first/Gamma-supplied archive): zoom `0.19073486`, 9 visible / 5 hidden singleton panels, On visualizer.
- **Mid** (current `thaum_painter_ui_small.zip`): zoom `0.23841858`, 8 visible / 6 hidden singleton panels, Delta visualizer.
- **Mini** (current `thaum_painter_ui_tiny.zip`): zoom `0.29802322`, 7 visible / 7 hidden singleton panels, Delta visualizer.
- All four supplied states carry identical Parchment palette roles: Background `255,255,255`; Dimmest `213,213,203`; Medium `170,152,133`; Bright `128,118,111`; Vivid `64,72,99`; Left Hand `111,170,81`; Right Hand `170,81,81`.
- The renderer `UiPalette::default()` is the source for **Navy**: Background `18,10,26`; Dimmest `42,42,65`; Medium `120,125,139`; Bright `224,232,208`; Vivid `139,245,198`; Left Hand `39,73,208`; Right Hand `220,52,38`.
- `ModuleRegistry` already persists/applies module state. Painter's current command-bar reset applies only module defaults; named layouts must additionally apply their authored camera state because zoom/view is part of all four supplied presets.
- `ToolPresetsModule` already proves SAVE, listed rows, inline double-left rename, double-right delete, `DoubleClick`, and `TextEntryField`; it lacks a reusable scrolling/list-controller boundary.

## affected-encapsulations
- `thaum-renderer/domain/`: edit
- `thaum-renderer/domain/modules/shared/`: edit
- `thaum-renderer/domain/modules/shared/preset-list/`: new
- `thaum-renderer/domain/modules/shared/ui-palette/`: edit
- `thaum-renderer/domain/ui-layout-presets/`: new
- `thaum-renderer/domain/persistence/ui-session-state/`: edit
- `thaum-renderer/domain/modules/individuals/ui-customization/`: edit
- `thaum-painter/domain/modules/individuals/tool-presets/`: edit
- `thaum-painter/domain/user-state/`: edit
- `thaum-painter/orchestration/build-commands/`: edit

## encapsulation-details
### `thaum-renderer/domain/`
- action: edit
- intent: declare renderer-owned layout preset state as a first-class domain boundary.
- interface delta: add `ui-layout-presets/` to the cascade.
- dependencies: none.
- consumers: renderer persistence and UI modules.
- artifacts: none.
- tests: contract/cascade validation.
- data: none.

### `thaum-renderer/domain/modules/shared/`
- action: edit
- intent: declare the reusable preset-list controller rather than leaving Tool Presets as the accidental owner of generic list behavior.
- interface delta: add `preset-list/` to the shared-module cascade and public re-exports.
- dependencies: existing `click-timing/`, `scroll-state/`, `scrollbar/`, and `text-entry/` seams.
- consumers: painter Tool Presets and renderer UI module.
- artifacts: none.
- tests: shared controller tests.
- data: none.

### `thaum-renderer/domain/modules/shared/preset-list/`
- action: new
- intent: own reusable named-preset list mechanics only: bounded rows, scrolling, hover, SAVE/add row, button-aware listed-row selection, double-left rename, double-right delete, inline name entry, and hotspots. It never owns a preset payload, persistence, colors, layouts, or application semantics.
- interface delta: expose a controller/view driven by item names and row count that emits `save`, `apply/select(index, button)`, `rename(index, name)`, and `delete(index)` events to its host.
- dependencies: shared click timing, scroll state/scrollbar, text entry, panel/text-cell primitives.
- consumers: `ToolPresetsModule` and `UiCustomizationModule`.
- artifacts: none.
- tests: row-to-event mapping; scroll/clamp; inline rename commit/cancel; first click still applies before second begins rename; double-right deletes; independent controllers do not share timers/scroll state.
- data: none.

### `thaum-renderer/domain/modules/shared/ui-palette/`
- action: edit
- intent: own named semantic palette snapshots because it already owns every palette role and active palette mutation.
- interface delta: add serializable `UiColorPreset { name, colors }`, full-role capture/apply/normalization, and stable starter presets **Navy** (current renderer default) and **Parchment** (J-supplied values).
- dependencies: none beyond the existing palette role/value seam.
- consumers: renderer UI-session state and UI module; future renderer applications may use the same palette library.
- artifacts: none.
- tests: both starter palettes contain every role and exact expected RGB; capture/apply round-trip; applying color never affects layout/camera inputs; legacy/malformed role lists normalize safely.
- data: none.

### `thaum-renderer/domain/ui-layout-presets/`
- action: new
- intent: own named renderer layout snapshots: a name, persisted camera/view state, and persisted singleton-module state. It is independent of disk paths, application-specific module IDs, palettes, and instance lifecycle.
- interface delta: export serializable `UiLayoutPreset` and capture helpers. Applying remains a callback handoff so this domain never owns a `ModuleRegistry`; application-specific starter layouts remain with their consumer.
- dependencies: existing persisted camera and module UI-state shapes.
- consumers: renderer UI-session state and UI module; painter supplies registry/camera callbacks and its authored starter entries.
- artifacts: none.
- tests: capture retains camera and module rect/seamless/hidden fields; palette cannot enter the shape; serialization round-trips arbitrary names/zooms; missing module IDs are harmless when the host applies its supplied state.
- data: none.

### `thaum-renderer/domain/persistence/ui-session-state/`
- action: edit
- intent: keep the renderer user-session envelope as the reusable carrier for live UI state plus both named user preset libraries.
- interface delta: add serde-defaulted `layout_presets: Vec<UiLayoutPreset>`, `color_presets: Vec<UiColorPreset>`, and a persisted initialization marker. Each consumer selects its own first-run starter layouts; the marker prevents a later empty user library from being repopulated after deliberate deletion.
- dependencies: `ui-layout-presets/` and shared `ui-palette/` presets.
- consumers: every renderer application persisting `PersistedRendererUiSessionState`, beginning with painter.
- artifacts: none.
- tests: old session JSON loads; new JSON round-trips both lists without color/layout cross-contamination; initialized delete-all stays delete-all after a later load.
- data: none.

### `thaum-renderer/domain/modules/individuals/ui-customization/`
- action: edit
- intent: rename the visible panel to **UI** and compose the existing semantic-role color editor with two independently scrollable preset lists: Layouts and Colors.
- interface delta: accept shared layout/color preset state and consumer callbacks to capture/apply a layout (camera + modules). Layout list: apply, save, double-left rename, double-right delete. Color list: left or right click applies, double-left rename, double-right delete. There is no reset control. The module continues to edit individual semantic roles beneath/alongside those lists without owning a registry, camera, document, or disk write.
- dependencies: `preset-list/`, `ui-layout-presets/`, `ui-palette/`, existing panel/gizmo seams.
- consumers: painter boot composition; future renderer consumers provide state handles/callbacks.
- artifacts: none.
- tests: each list scrolls independently; list events affect only its kind; layout application calls camera + modules and leaves palette unchanged; either primary color click applies only colors; individual role recoloring and gizmo persistence remain intact.
- data: none.

### `thaum-painter/domain/modules/individuals/tool-presets/`
- action: edit
- intent: retain painter-specific two-hand preset capture/apply semantics while delegating generic list interaction to the renderer shared preset-list controller.
- interface delta: adapt Tool Presets to emitted shared list events; preserve left/right/middle hand-apply behavior and existing save-option toggles.
- dependencies: `thaum-renderer/domain/modules/shared/preset-list/`.
- consumers: painter toolbox workflow.
- artifacts: none.
- tests: existing per-hand application/save-option behavior remains exact; shared rename/delete/scroll behavior replaces local duplication.
- data: none.

### `thaum-painter/domain/user-state/`
- action: edit
- intent: persist both renderer-owned preset libraries in the existing machine-local user-session file; never put them in a painting or shared session.
- interface delta: thread the expanded renderer UI session state through painter load/build/save without painter-specific copies.
- dependencies: renderer UI-session-state types.
- consumers: painter orchestration save/load.
- artifacts: existing per-user session JSON under painter orchestration artifacts.
- tests: painter session round-trip proves named layout/color libraries persist separately from painter document/tool state.
- data: none.

### `thaum-painter/orchestration/build-commands/`
- action: edit
- intent: compose the generic UI module with painter camera, `ModuleRegistry`, and preset stores; remove the now-unwanted command-bar reset action.
- interface delta: on a genuinely fresh painter user session, seed the four painter-authored layouts (**Grand**, **Large**, **Mid**, **Mini**) and the renderer's Navy/Parchment color entries, then mark the library initialized; give UI layout callbacks snapshot/apply both camera and module registry state; save user-created entries; remove `layout:reset` from menu/handler with no replacement button.
- dependencies: renderer UI preset and UI module interfaces; painter user-state load/save.
- consumers: painter runtime and Windows/Linux/macOS packaging commands.
- artifacts: existing user-session JSON only.
- tests: each Grand/Large/Mid/Mini entry restores exact authored camera + panel state; Navy/Parchment apply only colors; reset works only in UI; renamed/deleted user presets persist across restart.
- data: none.

## j-review-pass-2 (2026-12-11, post Windows delivery)
J reviewed the delivered Windows build and requested UX refinements before shipping:
- Rename the three UI-panel sections to **interface preset**, **interface scheme**, and **set scheme**.
- Rebalance the panel vertically: the three sections share the content rows equally, growing with panel height and scrolling their own overflow instead of clipping lower sections.
- Keep the UI panel open in all four starter layouts, placed right of the open content and top-aligned with the topmost open module; it may start partly outside the standard view.
- Camera pan/zoom presets: leave as a recorded potential improvement, not this pass (layout presets already capture camera zoom + HUD pan).

## phases
### phase-1 — research + plan refinement
- [#] inspect all four supplied session-state captures, establish Grand/Large/Mid/Mini zoom ordering, and record Parchment values.
- [#] confirm layout presets include camera/view state but exclude colors; color presets are an independent user-saveable library.
- [#] confirm two UI lists, scrolling, color left/right apply, and the required rename/delete gestures.
- [#] remove RESET UI entirely: named Layout/Color entries are the only UI setup switching surface.
- [#] inspect exact existing Tool Presets mechanics and finalize the smallest shared controller extraction without changing its two-hand semantics.
- [ ] finalize the UI module's dimensions, section order, and scrollbar presentation so the two lists and semantic color editor remain usable at every authored view.
- [ ] approve executable middle phases before implementation.

### phase-2 — `thaum-renderer/domain/modules/shared/preset-list/`
- [#] create the declared generic preset-list controller and focused tests.
- [#] support independent scroll/list/rename/delete state for more than one list on one module.
- [#] migrate painter Tool Presets onto it without changing tool-preset capture or left/right/middle apply semantics.

### phase-3 — `thaum-renderer/domain/modules/shared/ui-palette/`
- [#] add the typed color-preset model, full-role capture/apply, and exact Navy/Parchment starter entries.
- [#] prove color preset behavior cannot move modules/camera or mutate a painting.

### phase-4 — `thaum-renderer/domain/ui-layout-presets/`
- [#] create the declared typed layout-preset model with camera plus singleton-module state.
- [#] prove no palette values or instance lifecycle enter the generic shape.

### phase-5 — `thaum-renderer/domain/persistence/ui-session-state/`
- [#] persist both named libraries plus the backwards-compatible initialization marker.
- [#] prove user rename/delete/save state survives restart and an intentionally emptied library is not reseeded.

### phase-6 — `thaum-renderer/domain/modules/individuals/ui-customization/`
- [#] rename the panel to **UI**; build independently scrollable Layouts and Colors lists around the shared controller.
- [#] wire layout Save/apply/rename/delete and color apply/rename/delete interactions exactly as settled; provide no reset action.
- [#] retain individual semantic role editing and update local contract/truth/tests.

### phase-7 — `thaum-painter/domain/user-state/`
- [#] thread renderer layout/color libraries through painter's machine-local user state.
- [#] prove no preset data reaches painter files or shared-session transport.

### phase-8 — `thaum-painter/orchestration/build-commands/`
- [#] encode the exact Grand/Large/Mid/Mini captures as painter-owned first-run layout starters; compose painter camera/module callbacks and loaded preset stores into the renderer UI module.
- [#] remove the command-bar RESET LAYOUT action with no replacement reset button.
- [+] validate all four layouts and both color presets through focused model/session/entrypoint tests; running-app review remains phase-final Windows delivery work.

### phase-final — closure, builds, approval, release
- [#] run renderer and painter focused/unit/workspace validation.
- [#] deliver and manually review a Windows build with J across Grand/Large/Mid/Mini, Navy/Parchment, user-created presets, and scrolling.
- [+] apply J's review-pass-2 refinements: section renames, equal-share section heights with per-section scrolling, and the UI panel open top-right in all four starter layouts.
- [#] validate Linux, Windows, and macOS build/release lanes.
- [#] update GitHub release/push only after J approves the delivered Windows build.
- [#] mark the plan complete and commit/push approved work.

## post-implementation-notes
- 2026-12-11: phase-2 landed before the first UI list consumer: `PresetListController` now owns reusable save/apply/rename/delete/scroll mechanics; Painter Tool Presets consumes it with its left/right/middle payload behavior intact. The command-bar RESET LAYOUT action was removed with no replacement button. Focused renderer controller tests, Painter Tool Presets tests, and Painter entrypoint tests are green.
- 2026-12-11: phase-3 landed: `UiColorPreset` owns a serializable semantic-role-only palette snapshot with exact Navy and Parchment starters. Capture/apply and malformed-role normalization are covered in focused tests; no layout, camera, or document type enters its interface.
- 2026-12-11: phase-4 landed: `UiLayoutPreset` is a renderer domain boundary holding only a name, persisted camera/view, and host-supplied singleton-module state. It has no palette, document, registry, or instance lifecycle field; capture/serde tests preserve authored zoom and unknown module IDs.
- 2026-12-11: phase-5 landed: `PersistedRendererUiSessionState` now serializes independent layout/color libraries and a guarded one-time initialization marker. Legacy JSON defaults safely; an initialized empty library survives a serialization restart and rejects reseeding.
- 2026-12-11: phase-6 landed: the renderer's **UI** panel composes two independent scrollable preset controllers with application-supplied layout capture/apply callbacks, named color capture/apply, role editing, rename/delete, and no reset action. Focused tests prove layout application leaves palette untouched and color application never invokes the layout callback.
- 2026-12-11: phases 7–8 landed: Painter stores renderer-owned libraries only in its machine-local user-session envelope, seeds exact Grand/Large/Mid/Mini and Navy/Parchment entries once, and uses a frame-local bridge so the generic UI panel captures/applies the live Painter camera and singleton module registry without owning either. Menu label is **UI**. Focused user-state, authored-capture, entrypoint, UI-module, and shared-controller tests are green. Next: run a Windows build for J's manual review before any release action.
- 2026-12-11 (review pass 2): J's Windows-build feedback landed. The UI panel's sections are now **interface preset / interface scheme / set scheme**; section viewports split the panel's content rows equally (remainder to the preset lists) and each section scrolls its own overflow, including the seven set-scheme roles; and every starter layout carries the UI panel open, computed right of its rightmost open module and top-aligned with its topmost open module. Camera pan/zoom presets are recorded in `ui-customization/truth.md` as potential future work. Renderer and painter workspaces are green.
- 2026-12-11 (release): J approved the review-pass-2 Windows build. Version bumped to 0.1.13, tagged, and released through `release-thaum-painter`: GitHub Release v0.1.13 carries all three platform assets (linux tar.gz, windows zip, mac zip) built from pushed painter `76a7f5a` + renderer `0ac94bc`; the website entry/manifest were republished and the GitHub Pages deploy completed, so jartanddesign.com/thaum-painter serves 0.1.13.
- plan-finished: true
- project-git-commit: true
