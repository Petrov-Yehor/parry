# Demo for the README. Render: `vhs docs/demo.tape` (https://github.com/charmbracelet/vhs)
# Run from the repo root with `parry` on PATH (cargo install --path . or target/release in PATH).
Output docs/demo.gif
Set Theme "Dracula"
Set FontSize 26
Set Width 1200
Set Height 640
Set Padding 24
Set TypingSpeed 40ms

# Hidden setup: throw-away project, throw-away store.
Hide
Type "export PARRY_STORE=$(mktemp -d) PARRY_NO_TRASH=1 PS1='$ ' && SIM=$PWD/bench/agent-sim.sh && D=$(mktemp -d) && cd $D && git init -q && mkdir src && echo 'fn main() {}' > src/main.rs && echo 'API_KEY=sk-demo-123' > .env && clear"
Enter
Sleep 1s
Show

Type "ls -a"
Enter
Sleep 2s

# Simulated agent command (same hook JSON as Claude Code sends).
Type `bash $SIM "rm -rf src .env"`
Enter
Sleep 3s

Type "ls -a"
Enter
Sleep 2s

Type "parry undo"
Enter
Sleep 3s

Type "ls -a && cat .env"
Enter
Sleep 3s
