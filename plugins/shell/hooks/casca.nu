# casca shell hook for Nushell (tested with 0.117).
#
# Enable: add this one line to config.nu (with the real path):
#     use /path/to/casca/plugins/shell/hooks/casca.nu
# Disable: delete that line and start a new shell.
#
# Before each command and at each prompt it appends one JSON line to
# `<casca home>/shell/<shell pid>.jsonl`, but only while that `shell`
# directory exists (the casca-shell plugin creates it when it starts and
# removes it when it stops). Without casca it checks one path and returns.
# It adds to the existing hooks and replaces none. Any error inside is
# swallowed: it never breaks the prompt. The line format is in
# plugins/shell/README.md ("The report channel").
#
# Opt out for one command: start it with a space. Commands are cut to
# 4096 characters.

# The spool directory, or nothing when casca is not running.
def casca-spool [] {
    let home = ($env.CASCA_HOME? | default ($nu.home-dir | path join ".casca"))
    let dir = ($home | path join "shell")
    if ($dir | path exists) { $dir }
}

def casca-report [dir: string, line: record] {
    $"($line | to json --raw)\n" | save --append ($dir | path join $"($nu.pid).jsonl")
}

def casca-now-ms [] {
    (date now | into int) // 1_000_000
}

export-env {
    if not ($env.CASCA_SHELL_HOOKED? | default false) {
        $env.CASCA_SHELL_HOOKED = true
        # Once per shell: the tty this shell runs on (empty if none).
        $env.CASCA_SHELL_TTY = (try { ^tty | str trim } catch { "" })
        let start = {||
            try {
                let dir = (casca-spool)
                if $dir != null {
                    let command = (commandline)
                    if not (($command | str starts-with " ") or ($command | str trim | is-empty)) {
                        casca-report $dir {
                            v: 1, event: "start", shell: "nu", pid: $nu.pid,
                            tty: $env.CASCA_SHELL_TTY,
                            command: ($command | str substring --grapheme-clusters 0..<4096),
                            directory: $env.PWD, at_ms: (casca-now-ms)
                        }
                    }
                }
            }
        }
        let end = {||
            # Read first: nothing below may change them.
            let exit = ($env.LAST_EXIT_CODE? | default 0)
            let duration = ($env.CMD_DURATION_MS? | default "0")
            try {
                let dir = (casca-spool)
                if $dir != null {
                    casca-report $dir {
                        v: 1, event: "end", shell: "nu", pid: $nu.pid,
                        tty: $env.CASCA_SHELL_TTY, exit: $exit,
                        duration_ms: (try { $duration | into int } catch { 0 }),
                        at_ms: (casca-now-ms)
                    }
                }
            }
        }
        $env.config.hooks.pre_execution = ($env.config.hooks.pre_execution? | default [] | append $start)
        $env.config.hooks.pre_prompt = ($env.config.hooks.pre_prompt? | default [] | append $end)
        try {
            let dir = (casca-spool)
            if $dir != null {
                casca-report $dir {
                    v: 1, event: "session", shell: "nu", pid: $nu.pid,
                    tty: $env.CASCA_SHELL_TTY, directory: $env.PWD, at_ms: (casca-now-ms)
                }
            }
        }
    }
}
