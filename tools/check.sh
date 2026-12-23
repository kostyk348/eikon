#!/bin/sh
# Boot the kernel and fail unless the self-test passes. This is the gate CI runs.
set -e
cd "$(dirname "$0")/.."
cargo build --release --offline
LOG=$(mktemp)
# The kernel halts after the report, so qemu is expected to be killed by the timeout.
timeout 30 qemu-system-riscv64 \
    -machine virt -cpu rv64 -bios default \
    -kernel target/riscv64gc-unknown-none-elf/release/eikon \
    -nographic -monitor none -serial stdio -smp 1 -m 128M > "$LOG" 2>&1 || true
sed -n '/=== boot self-test ===/,$p' "$LOG"
if ! grep -q "=== PASS (failures: 0) ===" "$LOG"; then
    echo "FAILED: boot self-test did not pass" >&2
    echo "--- qemu output (tail) ---" >&2
    tail -30 "$LOG" >&2
    exit 1
fi
# The isolation proof is part of the gate, not an optional log line: a hostile
# guest must store outside its window, trap (store page fault), and leave the
# kernel alive on its own Sv39 page table.
if ! grep -q "PASS the guest's store to 0x80200000 trapped" "$LOG"; then
    echo "FAILED: isolation proof section missing or failed" >&2
    exit 1
fi
# M2 gate: the timer must trap out of U-mode, a spinning guest must be
# preempted, the hello guest must exit under the scheduler, and the hostile
# guest must fault while the kernel survives and releases every page.
for proof in \
    "PASS the timer trapped from U-mode and the kernel kept ticking" \
    "PASS the busy U-mode guest was interrupted by the timer more than once" \
    "PASS the scheduler switched contexts between U-mode tasks and the S-mode task" \
    "PASS the hello guest exited normally with its own exit code and counters" \
    "PASS the infinite U-mode loop was stopped at its deadline (cancel)" \
    "PASS the hostile guest trapped (store page fault) without taking the kernel down" \
    "PASS all guest page tables and window pages were released" \
    "PASS a new guest reuses the released page range and exits normally (no leak)" \
    "PASS the musl-static ELF parses: RISC-V, ET_EXEC, inside the 16 MiB window" \
    "PASS T1 musl-static guest ran in U-mode and exited with code 42" \
    "PASS T1 auxv is complete with a real AT_RANDOM (16 bytes, nonzero, not constant)" \
    "PASS T1 entry stack is 16-byte aligned and carries argc=1, envp=1" \
    "PASS T1 syscalls were all served; only the deliberate nr 999 probe returned -ENOSYS"
do
    if ! grep -q "$proof" "$LOG"; then
        echo "FAILED: preemption proof missing: $proof" >&2
        echo "--- qemu output (tail) ---" >&2
        tail -40 "$LOG" >&2
        exit 1
    fi
done
echo "OK: booted, self-test passed (including isolation, U-mode preemption, and Linux ABI T1)"
