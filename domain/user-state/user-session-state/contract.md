# thaum-painter/domain/user-state/user-session-state

## purpose
Own Painter's machine-local per-user session envelope and file I/O, carrying renderer UI state—including named layout/color libraries—without ever placing it in a painting or shared session.

## owns
- `PainterUserSessionState` and Painter-specific UI/tool/session fields
- user-session JSON path resolution and tolerant load/save behavior
- threading `PersistedRendererUiSessionState` through Painter's local session envelope
- Painter's fresh-boot camera default

## does not own
- named layout/color preset models, starter contents, or their live application
- painter document persistence, autosave, or multiplayer/session-relay transport
- application frame-loop save scheduling

## children-encapsulations
- none

## contents
- `user_session_state.rs`
  - session schema, Painter UI/tool conversion, local JSON I/O, camera default, and compatibility tests
- `contract.md`
  - boundary truth

## dependencies
- `thaum-painter/domain/painter-session/`: Painter tool and UI state
- `thaum-renderer/domain/persistence/ui-session-state/`: `PersistedRendererUiSessionState`

## exposed interfaces
- `painter_session_state_path(artifacts_root, user_id) -> PathBuf`
  - locate one user's machine-local session JSON
- `load_painter_user_session_state(path) -> Result<Option<PainterUserSessionState>>`
  - read a tolerant persisted user-session snapshot
- `save_painter_user_session_state(path, state) -> Result<()>`
  - write one persisted user-session snapshot
- `painter_default_camera() -> Camera`
  - provide Painter's no-session fresh-boot camera

## interface consumers
- `thaum-painter/orchestration/build-commands/`: user-session boot/load/save

## artifacts
- none

## tests
- inline `user_session_state.rs` tests
  - light
  - validates Painter tool/UI conversion, legacy defaults, and renderer layout/color preset library serde in user-only session state

## data
- none

## notes
- The renderer envelope is intentionally embedded whole, not copied into Painter fields, so library behavior stays renderer-owned while Painter retains local file I/O.
