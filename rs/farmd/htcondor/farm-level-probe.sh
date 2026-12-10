#!/bin/sh
# STARTD_CRON probe: publish farmd's latest decision as FarmBackfillAllowed.
# Reads only the tail of farmd's decision log (appended on every change); no /proc.
# A missing or unreadable log means "not allowed" (fail closed).
LOG=${FARM_LOG:-$HOME/.local/state/farm/decisions.jsonl}
line=$(tail -c 8192 "$LOG" 2>/dev/null | tail -n 1)
case $line in
  *'"selfplay_allowed":true'*) a=true ;;
  *) a=false ;;
esac
lvl=$(printf '%s' "$line" | sed -n 's/.*"level":"\([a-z_]*\)".*/\1/p')
echo "FarmBackfillAllowed = $a"
echo "FarmLevel = \"${lvl:-unknown}\""
