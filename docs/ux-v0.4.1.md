# UX v0.4.1 milestone — layout and navigation

The milestone does not bump the installer version or change the engine or Queen APIs.

- Chats and application destinations have explicit navigation and active state.
- Project/worker selection is separate from expanding their chat lists; selected sessions are scoped to the active place.
- Selecting a destination or opening a dialog closes the compact sidebar.
- At widths below 768px, the right panel starts closed and opens as a full-width view with a return action; the desktop overview retains its independent state.
- Compact title-bar actions remain available in the main menu. Local tools are disabled outside a local chat.
- Last local project is restored on restart, with fallback to the first existing project.
- Frontend CI is independent of the private Queen checkout and needs no cross-repository credential.

Manual verification: at 360, 767, 768 and 1280px check navigation, window controls, session selection, worker/local switching, keyboard focus, right panel/preview close, terminal and project menu actions; verify native Tauri window controls on Windows. Browser visual and native smoke checks are not covered by the unit tests.
