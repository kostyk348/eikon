#!/bin/sh
# Differential harness: the SAME riscv64 Linux ELF (assets/linux_hello.elf)
# runs under qemu-riscv64 (the reference Linux ABI) and under eikon. stdout is
# compared byte for byte and the exit code must match.
set -e
cd "$(dirname "$0")/.."
ROOT=$PWD
BIN=$ROOT/assets/linux_hello.elf
OUT=$ROOT/target/linux-abi
mkdir -p "$OUT"

if ! grep -q "=== PASS (failures: 0) ===" "$OUT/eikon.log" 2>/dev/null; then
    cargo build --release --offline -q
    timeout 45 qemu-system-riscv64 \
        -machine virt -cpu rv64 -bios default \
        -kernel target/riscv64gc-unknown-none-elf/release/eikon \
        -nographic -monitor none -serial stdio -smp 1 -m 128M > "$OUT/eikon.log" 2>&1 || true
fi

# Reference: qemu-riscv64 user mode, same argv[0], same environment, same cwd,
# same uname release as eikon reports.
( cd / && env -i PATH=/usr/bin:/bin EIKON_ABI=1 \
    timeout 20 qemu-riscv64 -r 6.1.0-eikon -0 linux-hello "$BIN" ) \
    > "$OUT/qemu.out" 2> "$OUT/qemu.err" || echo $? > "$OUT/qemu.code"
[ -f "$OUT/qemu.code" ] || echo 0 > "$OUT/qemu.code"

# Extract the guest's stdout from the kernel's serial log between the markers.
sed 's/\r$//' "$OUT/eikon.log" | awk '
    /^eikon: linux-abi stdout begin$/ { f=1; next }
    /^eikon: linux-abi stdout end$/   { f=0; next }
    f { print }
' > "$OUT/eikon.out"
ECODE=$(sed 's/\r$//' "$OUT/eikon.log" | sed -n 's/^  T1 guest: exit=\(-\{0,1\}[0-9]*\),.*/\1/p' | head -1)
[ -n "$ECODE" ] || ECODE=missing
QCODE=$(cat "$OUT/qemu.code")

echo "qemu-riscv64: exit=$QCODE stdout=$(wc -c < "$OUT/qemu.out") bytes"
echo "eikon:        exit=$ECODE stdout=$(wc -c < "$OUT/eikon.out") bytes"
if ! cmp -s "$OUT/qemu.out" "$OUT/eikon.out"; then
    echo "DIFF stdout (qemu vs eikon):" >&2
    diff -u "$OUT/qemu.out" "$OUT/eikon.out" >&2 || true
    exit 1
fi
if [ "$QCODE" != "$ECODE" ]; then
    echo "FAILED: exit code differs: qemu=$QCODE eikon=$ECODE" >&2
    exit 1
fi
echo "PASS differential Linux ABI: stdout identical ($(wc -c < "$OUT/eikon.out") bytes), exit=$QCODE"
