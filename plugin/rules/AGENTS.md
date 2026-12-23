# MapCode Rules

- Read `<mapcode_repo_map>` injected at session start before searching files.
- When target file and line range appear in the map, call `read_file(Path, StartLine, EndLine)` directly.
- For unfamiliar areas or large repos, call `mapcode:locate_files` with concise English technical keywords (1 call) instead of repeated greps.
- Call `mapcode:get_repo_map(scope)` to zoom into a directory or file outline.
- Before refactoring shared symbols, call `mapcode:get_impact(target)`.
