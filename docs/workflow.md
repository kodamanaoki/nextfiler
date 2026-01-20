# Development Workflow

## Build Verification

When confirming the completion of a build, follow these steps:

1.  **Execute Build Command**: Run `cargo build` (or `cargo run`, `cargo check`).
2.  **Capture Terminal State**: Explicitly obtain the state of the terminal (output, exit code) to verify the result.
    *   Do not rely solely on visual cues if running in a background process.
    *   Use tools like `read_terminal` or `command_status` to ensure the compilation was successful (exit code 0) and to check for warnings/errors.
3.  **Confirm Success**: Only proceed if the build was clean or errors are understood.

## Artifacts

All artifacts (including `task.md`, `implementation_plan.md`, `walkthrough.md`) must be written in **Japanese** (日本語).

## Version Control (GitKraken)

Use the GitKraken MCP server tools to manage version control.

1.  **Check Status**:
    *   Tool: `mcp_GitKraken_git_status`
    *   Action: Verify which files have been modified.
2.  **Stage Changes**:
    *   Tool: `mcp_GitKraken_git_add_or_commit`
    *   Action: `add`
    *   Description: Add specific files or all changes to the stage.
3.  **Commit Changes**:
    *   Tool: `mcp_GitKraken_git_add_or_commit`
    *   Action: `commit`
    *   Message: Provide a concise and descriptive commit message in Japanese.
4.  **Push to Remote**:
    *   Tool: `mcp_GitKraken_git_push`
    *   Action: Push the commits to the remote repository.
    *   Note: Ensure you are on the correct branch before pushing.
