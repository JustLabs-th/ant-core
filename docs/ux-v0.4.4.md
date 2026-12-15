# UX v0.4.4 — Workspace

Recent local projects are ordered by most recently opened. Duplicate folder registration is prevented using the existing path comparison (not canonical filesystem identity). Workspace search includes local projects, remote workers and chats, scopes local/remote results, sorts recent chats by engine timestamps and distinguishes identical session IDs across places. Worker availability is shown from the existing worker list; no new access is granted.

The local session overview displays searchable, deduplicated changed files and copyable paths, with created-file labels from the existing Git change tracker. It falls back to reported edit events when the tracker has no names. Stale change data from another thread is not displayed. This is a session file list, not a general filesystem explorer or remote filesystem browser. No new native filesystem command or write operation is introduced.

QA: duplicate folder, project ordering after restart, local/remote search, keyboard selection and IME, same session ID on separate workers, switch threads during change polling, empty and large file lists. Native Tauri and live remote behavior still need manual verification.
