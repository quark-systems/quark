# CLI or TUI

**Launch and isolate.** Build the binary once, by the repo's own command, and call it by its full path so that an installed copy is never tested by mistake. Give each drive its own home and configuration directories (`HOME`, `XDG_*`, the app's own variables) and its own working directory.

**Doctor.** The binary prints the version of this checkout, and the private home is empty or holds only what the run seeded.

**Drive.** A command that answers and exits: run it as a person types it and keep standard output, standard error and the exit code apart. One that draws a screen or asks questions: run it in its own terminal (a private tmux server, `tmux -L <name>`, or a pseudo-terminal), send keys, and read the screen back after each.

**Evidence.** The command line with what it printed and its exit code. For a TUI the screen as text after each key. Then a second look at what it changed: the files, the repository, the record.

**Traps.** Output changes when it is not a terminal (colors, width, pagers, prompts): try both, since people pipe it. Set the terminal's size. Try no arguments, `--help`, a wrong flag, a missing file and Ctrl-C: the exit code and the message are features.
