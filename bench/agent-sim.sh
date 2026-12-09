#!/usr/bin/env bash
# SIMULATION for demos: this is not a real Claude Code session.
set -u

PARRY_BIN="${PARRY_BIN:-parry}"

if [ "$#" -lt 1 ]; then
    echo "usage: $0 \"<command>\"" >&2
    exit 0
fi

CMD="$1"
CWD="$PWD"
TOOL_USE_ID="toolu_sim_$(date +%s)"

# JSON-escape backslashes and double quotes.
esc() {
    printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'
}

CMD_ESC="$(esc "$CMD")"
CWD_ESC="$(esc "$CWD")"

# (2) PreToolUse
PRE_JSON="{\"cwd\":\"$CWD_ESC\",\"session_id\":\"sim\",\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"$CMD_ESC\"},\"tool_use_id\":\"$TOOL_USE_ID\"}"
printf '%s' "$PRE_JSON" | "$PARRY_BIN" hook --agent claude-code >/dev/null 2>&1

# (3) Run the command
bash -c "$CMD" >/dev/null 2>&1

# (4) PostToolUse
POST_JSON="{\"cwd\":\"$CWD_ESC\",\"session_id\":\"sim\",\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"$CMD_ESC\"},\"tool_use_id\":\"$TOOL_USE_ID\",\"hook_event_name\":\"PostToolUse\",\"tool_response\":{}}"
POST_OUT="$(printf '%s' "$POST_JSON" | "$PARRY_BIN" hook --agent claude-code --event post 2>/dev/null)"

if [ -n "$POST_OUT" ]; then
    MSG="$(printf '%s' "$POST_OUT" | sed -n 's/.*"systemMessage":"\([^"]*\)".*/\1/p')"
    if [ -n "$MSG" ]; then
        printf '%s\n' "$MSG"
    fi
fi

exit 0
