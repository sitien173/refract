# Security

- Never place secrets, tokens, or passwords in source code, command arguments, or logs.
- Validate and sanitize external input at system boundaries.
- Launch subprocesses with argument lists instead of shell command strings.
- Never bypass permission gates, sandboxes, or access controls.
- Report missing credentials or blocked access instead of working around them.
