# AGENTS.md

## Documentation

- Document tvi core and its public API in `docs/`; put individual plugin and color preset setup and usage in `plugins/`.
- Use `docs/index.md` as the entry point: summarize purpose, workflow, scope, and exclusions, with brief descriptions and relative links. Each document under `docs/` links back to the index. Keep the index and related docs in sync; check relative links and Markdown formatting after edits.
- Write concise Japanese, leading with the purpose and what the feature does. In `docs/features/`, use one file per user-facing feature, not per module. Cover workflows, actions, outcomes, and limits; use tables for keybindings and commands.
- Keep design separate in `docs/design/`: explain module responsibilities, dependency direction, external library boundaries, and adapter roles. Use relative links rather than duplicating content. Omit details evident from code, but retain important contracts, constraints, and rationale.
- Avoid unnecessary headings, empty sections, and overly granular files. Distinguish agreed specifications from proposed extensions. Do not make progress or approval status permanent sections.

## Lua

- The Lua runtime must not reference individual plugins. Users load plugins and assign keys in their Lua configuration.
- For each new Lua plugin, add tests under `plugins/tests/` and register them in `plugins/tests/testrunner.lua`.
