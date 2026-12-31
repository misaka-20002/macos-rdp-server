#!/bin/bash
# Removes the reader of the login cards, a PC/SC IFD handler that server/service.sh installs, from the system smart-card
# driver directory. That is root-owned, so this needs admin rights: you'll get a single GUI password prompt.
set -euo pipefail

DEST="/usr/local/libexec/SmartCardServices/drivers/ifd-macrdp.bundle"
# One reader for each file; the first line marks it as ours, as in server/service.sh.
READER_CONF=/etc/reader.conf
MARK='# Written by install-ifd-handler.sh of macrdp'
ours() { [ "$(head -n 1 "$READER_CONF" 2>/dev/null)" = "$MARK" ]; }

# Run a shell command as root via one GUI auth prompt. Paths are single-quoted
# by callers; AppleScript string is double-quoted, so no escaping clash.
run_admin() {
    /usr/bin/osascript -e "do shell script \"$1\" with administrator privileges" >/dev/null
}

# Restart the PC/SC reader daemon so it drops any cached driver dylib (slotd keeps
# loaded IFD drivers in memory for its whole lifetime, so removing the file isn't
# enough — it must be restarted; launchd respawns it). MUST be SIGKILL: slotd
# ignores SIGTERM, and `killall` can't match it (its process `comm` is truncated
# past 15 chars).
#
# CRITICAL: do NOT run `pkill -f com.apple.ifdreader` inside the privileged
# command. When it runs via `osascript … do shell script "…" with
# administrator privileges`, that osascript's OWN command line literally contains
# the string "com.apple.ifdreader", so `pkill -f` matches and SIGKILLs its own
# osascript (exit 137 → a false failure even though the work already happened).
#
# So restart it through launchd by job label: no process-name matching at all. If that fails, fall back to
# explicit PIDs resolved HERE, before any osascript exists, and only ROOT-owned
# ones (`pgrep -U 0`): slotd runs as root, and a user process named like it must
# never be SIGKILLed by the privileged command. Best-effort + grouped so it
# never masks a failed removal.
SLOTD_PIDS="$(pgrep -U 0 -f com.apple.ifdreader 2>/dev/null | tr '\n' ' ' || true)"
# No double quotes in it: it ends up inside run_admin's AppleScript string.
if [ -n "${SLOTD_PIDS// /}" ]; then
    KILL_FALLBACK="kill -9 $SLOTD_PIDS 2>/dev/null"
else
    KILL_FALLBACK="false"
fi
RESTART_SLOTD="{ launchctl kill SIGKILL system/com.apple.ifdreader 2>/dev/null || $KILL_FALLBACK || true; }"

echo "==> Removing $DEST (admin required)"
if ours; then CONF="rm -f '$READER_CONF' &&"; else CONF=""; fi
run_admin "rm -rf '$DEST' && $CONF $RESTART_SLOTD"
echo "Removed. (slotd restarted; the reader is gone on its next load.)"
