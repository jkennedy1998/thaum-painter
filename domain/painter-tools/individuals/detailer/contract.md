# thaum-painter/domain/painter-tools/individuals/detailer

## purpose
Register the one Detailer tool and its per-hand add/erase, multi-weight, and free/indexed color properties.

## owns
- Detailer registration descriptor

## does not own
- detail-stroke session behavior, owned by `painter-session/tool-state/`
- property panel rendering, owned by `modules/individuals/hand-settings/`

## children-encapsulations
- none

## contents
- `detailer_tool.rs` — Detailer registration implementation
- `contract.md` — this boundary

## dependencies
- `painter-tools/`: `RegisteredTool`, `ToolDescriptor`, `require_by_id`

## exposed interfaces
- none

## interface consumers
- `painter-tools/registry.rs`: `DetailerTool::descriptor`

## artifacts
- none

## tests
- `detailer_resolves_its_own_descriptor` — light

## data
- none

## notes
- Add and erase are one per-hand property, never separate registered tools.
- Color mode (J 2026-12-06) is a per-hand Detailer property: `free` retains the coverage-ratio RGB blend and `indexed` snaps that same blend to the open file palette.
- multi-weight (J 2026-11-09): one per-hand toggle, defaulting to multi; cross-weight resolve only fires while the hand's weight channel is unlocked — a locked weight keeps the resolve scoped to the cell's own weight.
- A Detailer size is this hand's remembered Detailer size, shared through the standard per-tool size state; Detailer uses a round subcell footprint and supports large programmatic sizes.
- An additive re-touch of a fully saturated glyph is a valid color-only edit: it keeps that glyph/weight and previews/commits the existing-ink coverage-ratio color blend.
- Future idea (J 2026-12-27, not built): a per-hand `flow` property channel — how much ink a stroke lays down per dab, tapering at the edges (softness) rather than blending toward the background with alpha. What flow means exactly, and whether it applies to brush/eraser too, is undecided; figure it out when flow is designed.
