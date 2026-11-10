Help the user turn a repeatable task into a skill, then save it with the
`create_skill` tool.

1. Find out what the skill is for. If the request is vague, ask briefly:
   what task it covers, when it should be used, and any rules or steps that
   must always be followed. If the conversation already shows the workflow
   (the user just walked you through it), draft from that instead of asking.
2. Choose a short `name`: lowercase letters, digits and `-` (e.g.
   `release-notes`, `db-migration`).
3. Write the `description` in one sentence that says what the skill does
   AND when to use it, e.g. "Write release notes from git history. Use when
   the user asks for a changelog or release notes." The model only sees
   this line until it loads the skill, so name the trigger words.
4. Write the `instructions` in Markdown, addressed to the model that will
   follow them later:
   - Lead with the goal, then numbered steps.
   - State hard rules plainly ("Always…", "Never…") and say why if not obvious.
   - Include the exact commands, file paths, formats or templates to use.
   - Keep it focused; one skill per kind of task. Under ~200 lines.
   - Don't repeat general coding advice the model already knows.
5. Pick the `scope`: `project` if it is about this repository (its build,
   conventions, deploy) so it can be committed and shared; `user` if it is
   personal and useful in every project. If unclear, ask.
6. Show the user the name, description and scope in one or two lines,
   then call `create_skill`. Only set `overwrite` when the user asked to
   replace an existing skill.
7. After it is saved, tell the user they can run it with `/<name>` or just
   describe the task.

To change an existing skill, load it with the `skill` tool first, then call
`create_skill` with the full new instructions and `overwrite: true`.
