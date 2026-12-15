# UX v0.4.5 — Code review

Adds a read-only review dialog for completed recorded Codex patches, from the local session overview or individual assistant turns (including remote chats where the events are available). Filter files, browse successive patches per file, inspect old/new line numbers, color-coded additions/removals and context, and copy the original patch. Large diffs paginate at 500 rows. Added/deleted files use the engine's full-text change kind; unstructured patches are shown raw without invented counts. Failed and running file changes are excluded.

The native change summary is based on recorded completed Codex patches, not a fresh Git working-tree status or diff. The review does not merge historical patches into a net diff and cannot show shell edits that never produced a file-change event. No arbitrary filesystem reads, Git staging, revert, or write permissions are added. Syntax coloring refers to diff lines, not language-specific syntax highlighting.

QA: added/deleted/renamed files, multiple hunks, multiple edits to one file, binary/raw patch, empty patch, 500+ rows, narrow screens, copying and switching sessions. Frontend unit tests cover parsing and grouping; native runtime and live remote verification remain separate.
