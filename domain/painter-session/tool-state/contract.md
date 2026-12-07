# thaum-painter/domain/painter-session/tool-state

## purpose
Own live tool settings and active authoring-hand state for the painter session.

## owns
- active tool selections
- left/right hand brush state, including the clear character (`' '`) that makes any standard paint tool clear cells
- per-hand color, glyph, weight, fill-connectivity (adjacent/diagonal/all), and fill-through-depth source-of-truth state; each tool remembers its own shared brush size per hand, with a bounded programmatic range rather than Detailer's former 5px ceiling
- the hand's 3d toggle as the shared depth property: with `fill_3d` on, fill's flood reaches through the camera's depth axis over the canvas's content span, and lasso repeats its enclosed region on every depth layer of that span; with it off both stay plane-bounded. Connectivity (adjacent/diagonal/all) governs the flood in every depth mode
- the live file palette in session state: loaded from the open document, edited through the palette module seam (`set_file_palette` / `add_file_palette_color` / `remove_file_palette_color` / `file_palette()`), and written back on save; hand colors stay raw RGB and palette edits never rewrite painted cells; the palette never empties — the last remaining color is refused
- the rule that hand color can be either direct RGB or a material-backed choice
- edit-channel masks
- per-hand image-versus-selection target state
- fill's region sensing follows the hand's Select row directly (J 2026-09-10, per hand): the Select row's graphic/color/weight toggles decide which channels the flood compares, both when sensing paint regions and when flood selecting; the old `fill_match_channels` opt-in row was removed as redundant
- picker session behavior: click-only cell sampling into a hand's graphic/color/weight, gated by the picking hand's Select row (the same gfx/color/weight mask the fill uses for flood walls), with per-hand `pick_opposite_hand` routing a sample to the opposite hand and `picker_detail` selecting the active layer or the resolved visible-layer composite. Size-N footprints fold through the raster interpolation seam (`blend_cell_run`); a footprint straddling clear fades the folded pick toward the dot `.` clear-transition glyph by the footprint's clear fraction — the same one-sided fade curve raster interpolation uses (J 2026-09-12)
- the `PaintTool` enum and per-tool session behavior match arms (edit/select semantics) — the thin enum <-> registry bridge and the property manifest delegation now read from `domain/painter-tools/`
- lasso session behavior: in-progress bound accumulation (`lasso_stroke`), release-time enclosed-region fill through the channel mask, and release-time selection-surface application
- detailer session behavior: the in-progress typeface-derived subcell buffer, existing-ink coverage ratio, round extensible footprint, pending nearest-glyph/weight/color preview, and one release request carrying the resolved glyph, weight, and optional additive color (including saturated color-only re-touches) (`detailer_stroke`); its multi-cell footprint follows the captured user view plane (`right` and screen-down) while cells remain ordinary glyphs; continuous canvas-pointer mapping and document writes stay outside this boundary
- text-entry and paste option state that belongs to the live session

## does not own
- persistent file schema ownership
- pure tool operations
- history ownership

## children-encapsulations
- none

## contents
- `contract.md`
  - tool-state contract
- `tool_state.rs`
  - live left/right hand tool-state, selection-gated image editing, masked paint application, lasso release fill/selection application, including blank-glyph preservation on empty cells
- stamp seams: `stamp_changes_for_hand` places the hand user's copied world cells at an anchor with the copied cells' own graphic/color/weight (enabled edit channels paste the copied value, locked channels keep the target cell's existing value, selection-gated, any-locked-channel stamps skipping empty target cells entirely under the unified empty-cell rule), and `stamp_preview_cells` pairs current cells with the upcoming stamp for the two-phase flash
- source-of-truth from J (void marker): in the as-it-is phase of the lasso/stamp/selection flash, an empty cell (absent or authored blank) displays as a vivid `●` glyph at weight 0 instead of an invisible space, so coverage over voids stays readable. The other flash phase is unchanged.
- `lasso_stroke.rs`
  - in-progress lasso bound accumulation (`LassoStroke`) and its overlay preview cell group (path only, never the interior)
- `detailer_stroke.rs`
  - `DetailerStroke` subcell buffer plus shared `DetailerSession` preview/release lifecycle
- `truth.md`
  - J's typeface-local detailer decision

## dependencies
- `thaum-painter/domain/painter-operations/`
- `thaum-painter/domain/painter-session/paint-color/`
- `thaum-painter/domain/painter-session/clipboard/` (stamp consumes `WorldCopyData` payload shapes)
- `thaum-painter/domain/painter-tools/`
- `thaum-painter/domain/file/storage/`
- `thaum-renderer/domain/cell-graphic/shape-fade/`: `ShapeFade` nearest-glyph resolution
## exposed interfaces
- none

## interface consumers
- painter-session

## artifacts
- none

## tests
- inline `#[cfg(test)]` in `tool_state.rs`
  - light
  - validates per-hand tool selection, shared brush properties and clear-character behavior, selection-gated image editing, fill masking, lasso enclosed-region fill/selection, fill's Select-row channel matching, and the per-tool property-row manifest
  - validates live file-palette state: load-from-file seeding, add dedupe, remove round trips, empty-list fallback to the shipped default, and palette survival through session continuity
- inline `#[cfg(test)]` in `lasso_stroke.rs`
  - light
  - validates lasso stroke accumulation
- inline `#[cfg(test)]` in `detailer_stroke.rs`
  - light
  - validates detail stroke alpha accumulation, existing-ink coverage ratios, nearest-glyph resolution (weight-scoped and cross-weight), shared pending preview, and exactly-one release request

## data
- none

## notes
- source-of-truth from J: left and right mouse buttons should map to separately assignable painter tools, matching the old painter's hand-based workflow.
- source-of-truth from J: the color and weight selected for the left and right mouse button should live as a single source of truth and support tool-side shenanigans.
- this now stores painter-facing color choice through `paint-color/` so flat sprite colors and material palettes share one hand-state seam.
- source-of-truth from J: left/right masking between image editing and selection editing was useful and should come back.
- source-of-truth from J: once a selection exists, image-editing tools should have one common seam that limits edits to the selected cells so brush, clear-character fill, rect tools, and future delete actions all obey the same rule.
- source-of-truth from J: left/right channel locks for character, weight, or color were useful for in-depth illustration where only some layers should change. (Later superseded: J called locks bloat and they were removed entirely — see below.)
- source-of-truth from J: tools use properties; tools that share the same property UI reuse the same panel pieces, all tool properties stay tracked per tool, and the properties panel hides rows neither the left nor right hand's tool uses so panels stay thin as tools gain properties.
- registration truth (id, label, icon, property rows, hotkey) moved to the `domain/painter-tools/` registry; this encapsulation keeps session behavior match arms until per-tool behavior migration and owns the small enum <-> registry bridge that drift-tests against the registry.
- cross-tool selection behavior is not re-decided here: shared rules live in `domain/painter-tools/shared/` and this encapsulation consumes them.
- when graphic editing is disabled and the user edits an empty cell, painter now preserves that cell's implicit blank glyph (`' '`) rather than silently swapping in the hand's current graphic.
- source-of-truth from J 2026-09-12 (supersedes the picker-reads-edit-toggles truth): the picker's channel gating reads the same Select row as the paint bucket — there it decides which neighbors count as flood walls, here it decides which hand channels the click actually changes (picking hand's Select row; with opposite hand on, a picking hand without gfx select-toggled hands only color and weight to the opposite hand). Edit toggles decide what a hand paints, not what its picker samples.
- source-of-truth from J: channel locks were bloat and largely not used and have been removed entirely (row, `ChannelLocks`, setter guards, persistence field); nothing gates pick-panel or weight-stepper updates anymore.
- source-of-truth from J: fill's use of the Select row to decide flood-match channels is not standard select behavior — it is now a fill-specific opt-in (`fill_match_channels`, per hand, persisted); with it off, flood select matches on every channel and the Select row does not gate it.
- source-of-truth from J: the opposite-hand picker property toggles independently per hand.
- source-of-truth from J: the lasso tool equips per hand, records its bound with press-drag-release, and on release fills the enclosed cells with the selected character — including the clear character — so the fill flows through the same hand-state seams as brush/fill, and it only edits within the selected tiles.
- the right hand defaults to Brush equipped with the clear character, and every paint tool clears through the common blank-cell write seam.
- source-of-truth from J (empty-cell placement rule): if ANY of the three edit channels (graphic/color/weight) is locked, strokes and stamps must not place on empty cells — a locked channel has no existing value to keep there, so a partial edit cannot resolve. Only an all-unlocked hand authors new cells; locked-channel edits still restyle existing cells in place. Implemented in `resolved_painted_cell` (brush/fill/lasso seam) and the `stamp_changes_for_hand` empty-target guard.
