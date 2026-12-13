#!/bin/bash
# Usage: hidden-card-check.sh <openproof binary>. Runs in the macOS VM.
B=$1; cd "$(dirname "$0")"
card() { echo "{\"id\":\"$1\",\"category\":\"spelling\",\"original\":\"$2\",\"replacement\":\"$3\",\"before\":\"$4\",\"after\":\" here.\",\"chunk\":false}"; }
A=$(card A teh the "I saw ")
Bc=$(card B recieve receive "Long sentence so that card B is a different width and height from card A, and wraps onto a second line when it is drawn, I ")
rm -f in.fifo dbg.json; mkfifo in.fifo
OPENPROOF_CARD_DEBUG_FILE=$PWD/dbg.json $B card < in.fifo > out.txt 2>/dev/null & P=$!
exec 3> in.fifo; sleep 2
# 1) 200 show -> hide cycles
bad=0
for gap in 0 0.02 0.1 0.5; do for i in $(seq 1 50); do
  echo "{\"cmd\":\"show\",\"x\":684,\"y\":562,\"card\":$A}" >&3; sleep $gap; echo '{"cmd":"hide"}' >&3; sleep 0.3
  w=$(./window-bounds-of-pid $P); case "$w" in *-32000*|"") ;; *) bad=$((bad+1));; esac
done; done
echo "CYCLES: $((200-bad)) of 200 hides left nothing on screen ($(( (200-bad)*100/200 ))%)"
# 2) display change after hide
back=0
for i in 1 2 3 4 5; do
  echo "{\"cmd\":\"show\",\"x\":684,\"y\":562,\"card\":$A}" >&3; sleep 0.5; echo '{"cmd":"hide"}' >&3; sleep 0.5
  if ! ./display-mode-flip >/dev/null; then back=$((back+1)); echo "  display change $i: display-mode-flip failed"; continue; fi
  w=$(./window-bounds-of-pid $P); case "$w" in *-32000*|"") ;; *) back=$((back+1)); echo "  display change $i: hidden card back on screen at $w";; esac
done
echo "DISPLAY CHANGE: $((5-back)) of 5 kept the hidden card off screen"
# 3) card A, hide, card B: B must be drawn
ok=0
for i in $(seq 1 20); do
  rm -f dbg.json
  echo "{\"cmd\":\"show\",\"x\":684,\"y\":562,\"card\":$A}" >&3; sleep 0.4; echo '{"cmd":"hide"}' >&3; sleep 0.3
  echo "{\"cmd\":\"show\",\"x\":300,\"y\":300,\"card\":$Bc}" >&3; sleep 0.6
  w=$(./window-bounds-of-pid $P); id=$(grep -o '"id":"[AB]"' dbg.json 2>/dev/null)
  [ "$id" = '"id":"B"' ] && [ -n "$w" ] && ok=$((ok+1))
  [ $i = 20 ] && { screencapture -x -R ${w%%,*},$(echo $w|cut -d, -f2),$(echo $w|cut -d, -f3),$(echo $w|cut -d, -f4) $PWD/cardB.png; echo "  last: window $w, debug $id"; }
  echo '{"cmd":"hide"}' >&3; sleep 0.3
done
echo "REPAINT: $ok of 20 showed card B on screen after a hide"
grep -c '"event":"size"' out.txt | sed 's/^/  size events: /'
echo '{"cmd":"quit"}' >&3; exec 3>&-; sleep 1; kill $P 2>/dev/null || true
fail=; [ $bad = 0 ] || fail="$fail cycles"; [ $back = 0 ] || fail="$fail display-change"; [ $ok = 20 ] || fail="$fail repaint"
[ -z "$fail" ] && { echo PASS; exit 0; }; echo "FAIL:$fail"; exit 1
