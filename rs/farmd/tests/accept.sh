#!/usr/bin/env bash
# Stage 0 acceptance measurements on a joined box. Prints one CSV-ish line per trial.
#   accept.sh ci   [N]   test 1: a CI job start clears self-play (target < 1 s)
#   accept.sh game [N]   test 2: a game launch frees GPU memory and caps farm CPU (target < 5 s); WSL2 only
#   accept.sh ram  [dropcache]  test 6: Windows free RAM curve after killing a memory-holding worker; WSL2 only
set -euo pipefail
FARM=${FARM:-$HOME/.local/bin/farm}
BASE=/sys/fs/cgroup/user.slice/user-$(id -u).slice/user@$(id -u).service
SP=$BASE/farm.slice/farm-selfplay.slice
TR=$BASE/farm.slice/farm-train.slice
PS=/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe
CMD=/mnt/c/Windows/System32/cmd.exe
SMI=$(command -v nvidia-smi || echo /usr/lib/wsl/lib/nvidia-smi)
SCR=${TMPDIR:-/tmp}/farm-accept; mkdir -p "$SCR"

now() { date +%s.%N; }
populated() { grep -q 'populated 1' "$1/cgroup.events" 2>/dev/null; }
gpu_used() { "$SMI" --query-gpu=memory.used --format=csv,noheader,nounits | head -1; }
wait_for() { # wait_for TIMEOUT_S CMD...  -> prints elapsed seconds or "timeout"
  local t0 lim=$1; shift; t0=$(now)
  while ! "$@"; do
    if (( $(echo "$(now) - $t0 > $lim" | bc) )); then echo timeout; return 1; fi
    sleep 0.02
  done
  echo "$(now) - $t0" | bc
}
not() { ! "$@"; }

test_ci() {
  local n=${1:-5}
  cp /bin/sleep "$SCR/Runner.Worker"
  echo "trial,ci_to_selfplay_empty_s"
  for i in $(seq "$n"); do
    printf 'waiting for self-play to be running and no real CI job...\n' >&2
    wait_for 600 populated "$SP" >/dev/null
    while pgrep -x Runner.Worker >/dev/null; do sleep 1; done
    sleep 2
    local t0; t0=$(now)
    "$SCR/Runner.Worker" 5 &
    local pid=$!
    while populated "$SP"; do sleep 0.005; done
    echo "$i,$(echo "$(now) - $t0" | bc)"
    wait "$pid"
  done
}

test_game() {
  local n=${1:-3}
  local wtemp; wtemp=$("$CMD" /c 'echo %TEMP%' 2>/dev/null | tr -d '\r')
  local games; games=$("$CMD" /c 'echo %APPDATA%' 2>/dev/null | tr -d '\r')\\farm\\games.txt
  "$PS" -NoProfile -Command "Copy-Item C:\\Windows\\System32\\PING.EXE '$wtemp\\farmtestgame.exe' -Force; if (-not (Select-String -Quiet -Path '$games' -Pattern '^farmtestgame$')) { Add-Content '$games' 'farmtestgame' }" >/dev/null
  echo "trial,train_killed_s,cpu_capped_s,gpu_freed_s,gpu_before_mib,gpu_after_mib"
  for i in $(seq "$n"); do
    wait_for 600 populated "$TR" >/dev/null; sleep 8
    local before; before=$(gpu_used)
    local t0; t0=$(now)
    "$PS" -NoProfile -Command "Start-Process -WindowStyle Hidden '$wtemp\\farmtestgame.exe' -ArgumentList '-n','40','127.0.0.1'" >/dev/null &
    # Poll all three conditions together; record when each first holds.
    local kill_s=timeout cap_s=timeout gpu_s=timeout el
    while :; do
      el=$(echo "$(now) - $t0" | bc)
      [[ $kill_s == timeout ]] && ! populated "$TR" && kill_s=$el
      [[ $cap_s == timeout ]] && ! grep -q '^max' "$BASE/farm.slice/cpu.max" && cap_s=$el
      [[ $gpu_s == timeout ]] && (( $(gpu_used) < before - 4000 )) && gpu_s=$el
      [[ $kill_s != timeout && $cap_s != timeout && $gpu_s != timeout ]] && break
      (( $(echo "$el > 20" | bc) )) && break
      sleep 0.05
    done
    echo "$i,$kill_s,$cap_s,$gpu_s,$before,$(gpu_used)"
    "$PS" -NoProfile -Command "Stop-Process -Name farmtestgame -Force -ErrorAction SilentlyContinue" >/dev/null
    wait
  done
}

win_free_mib() { "$PS" -NoProfile -Command '[int]((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory/1024)' | tr -d '\r'; }

test_ram() {
  local mode=${1:-plain}
  wait_for 600 populated "$SP" >/dev/null; sleep 20
  echo "mode=$mode wslconfig: $(grep -i -E 'autoMemoryReclaim|memory=' /mnt/c/Users/*/.wslconfig 2>/dev/null | tr '\r\n' '  ')"
  echo "t_s,windows_free_mib,guest_memavail_mib"
  local t0; t0=$(now)
  echo "before,$(win_free_mib),$(( $(awk '/MemAvailable/{print $2}' /proc/meminfo) / 1024 ))"
  trap '"$FARM" gaming off >/dev/null' EXIT
  "$FARM" gaming on >/dev/null
  while populated "$SP"; do sleep 0.01; done
  if [[ $mode == dropcache ]]; then
    ${FARM_ROOT_CMD:?set FARM_ROOT_CMD to a root runner, e.g. sudo} sh -c 'echo 1 > /proc/sys/vm/drop_caches; echo 1 > /proc/sys/vm/compact_memory'
  fi
  for at in 0 1 5 30 60; do
    while (( $(echo "$(now) - $t0 < $at" | bc) )); do sleep 0.1; done
    echo "$at,$(win_free_mib),$(( $(awk '/MemAvailable/{print $2}' /proc/meminfo) / 1024 ))"
  done
  "$FARM" gaming off >/dev/null
}

case ${1:-} in
  ci) test_ci "${2:-5}";;
  game) test_game "${2:-3}";;
  ram) test_ram "${2:-plain}";;
  *) echo "usage: $0 ci [N] | game [N] | ram [plain|dropcache]"; exit 2;;
esac
