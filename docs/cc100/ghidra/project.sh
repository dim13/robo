#!/bin/sh
# (Re)import the firmware and the boot loader, analysed and named, into the Ghidra
# project ../../CC100.gpr. Same requirements as build.sh. Close the project in Ghidra first.
set -e
GHIDRA=${GHIDRA:-/opt/homebrew/opt/ghidra/libexec}
D=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
P=$(CDPATH= cd -- "$D/../.." && pwd)
"$GHIDRA/support/sleigh" "$D/H8S/data/languages/h8s_advanced.slaspec" > /dev/null 2>&1
H="$GHIDRA/support/analyzeHeadless"
L=$(mktemp)
trap 'rm -f "$L"' EXIT
"$H" "$P" CC100 -overwrite \
	-import "$P/cc100ver230.bin" -loader BinaryLoader -processor H8S:BE:32:advanced \
	-scriptPath "$D/scripts" -preScript Setup.java \
	-postScript Names.java "$D/../symbols.txt" > "$L" 2>&1 || { cat "$L"; exit 1; }
"$H" "$P" CC100 -overwrite \
	-import "$D/../boot/boot.bin" -loader BinaryLoader -processor H8S:BE:32:advanced \
	-scriptPath "$D/scripts" -preScript BootSetup.java \
	-postScript BootPost.java \
	-postScript Names.java "$D/../boot/symbols.txt" > "$L" 2>&1 || { cat "$L"; exit 1; }
