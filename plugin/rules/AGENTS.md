# MapCode Navigation Rules

- Read `<mapcode_repo_map>` injected at session start before running broad file or text searches.
- When the target file and line range are visible in the map, call native `read_file(Path, StartLine, EndLine)` directly.
- For unfamiliar areas or larger repos, call `mapcode:locate_files` with concise English technical keywords (1 call) instead of repeated broad greps.
- Use `mapcode:get_repo_map(scope)` to expand a directory or inspect a single file's outline and dependencies.
- Before refactoring a shared symbol or core file, call `mapcode:get_impact(target)` to verify blast radius and affected entrypoints.
