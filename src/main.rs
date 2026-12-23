// eikon - a homoiconic kernel.
//
// One sentence: the machine is an image of forms, the language is the interface,
// and everything the kernel does is a form going in and a form coming out.
//
// Temple OS as the attitude: one person, one language, one machine, no layers
// between the program and the metal, the compiler and the shell in the same
// system, everything visible. Not Temple OS as the code: this kernel has
// capabilities and immutable generations, because those are the two things our
// own work (document-addressed state, contracts, evidence) proved worth having.
//
// Boots under OpenSBI on qemu-system-riscv64 -machine virt. No bootloader of our
// own, no crates, no allocator, no scheduler yet. It prints, it evaluates, it
// commits, it audits - and every claim below is a check that runs at boot.

#![no_std]
#![no_main]

mod bytecode;
mod eval;
mod mmu;
mod sched;
mod store;
mod trap;
mod user;
mod virtio;
mod image;
mod linux;
mod print;
mod read;
mod serial;
mod val;

use image::Kernel;
use val::{Val, NIL};

// The boot image: a program that is also data, printed back byte for byte.
const BOOT_IMAGE: &str = r#"
; eikon boot image - read, evaluated, then committed as the root form
(def (fact n) (if (< n 2) 1 (* n (fact (- n 1)))))
(def (fib n)  (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
(def sq (lambda (x) (* x x)))
(def base (list 'plant 200 1))
(print (fact 10))
(print (fib 15))
(print (sq 7))
base
"#;

pub static mut KERNEL: Kernel = Kernel::new();
static mut ROUNDTRIP: [u8; 4096] = [0; 4096];

core::arch::global_asm!(
    r#"
.section .text.entry
.global _start
_start:
    # OpenSBI jumps here in S-mode with the MMU off, a0 = hartid, a1 = dtb.
    # Rust assumes .bss is zero: make it true before touching any static.
    la t0, __bss_start
    la t1, __bss_end
1:  bgeu t0, t1, 2f
    sd zero, 0(t0)
    addi t0, t0, 8
    j 1b
2:  la sp, __stack_top
    call kernel_main
3:  j 3b
"#
);

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    serial::write_str("\nPANIC: ");
    if let Some(m) = info.message().as_str() {
        serial::write_str(m);
        serial::write_str(" at ");
    }
    if let Some(l) = info.location() {
        serial::write_str(l.file());
        serial::write_str(":");
        serial::write_num(l.line() as i64);
    }
    serial::write_str("\n");
    loop {}
}

fn sym(k: &Kernel, s: &'static str) -> Val {
    Val::Sym(k.heap.intern(s).unwrap_or(0))
}

/// Read and evaluate a source string in the global environment.

/// Count rows with this verdict in the root form. The report is a value, so it
/// can be read back like any other value - that is the point of making it one.
fn verdict_count(k: &Kernel, want: &str) -> usize {
    let root = k.img.root();
    let mut n = 0;
    if !matches!(root, Val::Cons(_)) {
        return 0;
    }
    let mut items = match k.heap.cdr(root) {
        Ok(v) => v,
        Err(_) => return 0,
    };
    while let Val::Cons(_) = items {
        if let Ok(row) = k.heap.car(items) {
            if let Ok(rest) = k.heap.cdr(row) {
                if let Ok(rest2) = k.heap.cdr(rest) {
                    if let Ok(Val::Sym(s)) = k.heap.car(rest2) {
                        if k.heap.sym_name(s) == want {
                            n += 1;
                        }
                    }
                }
            }
        }
        items = match k.heap.cdr(items) {
            Ok(v) => v,
            Err(_) => break,
        };
    }
    n
}

fn eval_str(k: &Kernel, src: &'static str) -> Result<Val, &'static str> {
    let mut r = read::Reader::new(src);
    let mut forms = r.all(&k.heap)?;
    let mut last = NIL;
    while let Val::Cons(_) = forms {
        last = eval::eval(k, NIL, k.heap.car(forms)?)?;
        forms = k.heap.cdr(forms)?;
    }
    Ok(last)
}

fn is_int(v: Val, n: i64) -> bool {
    matches!(v, Val::Int(x) if x == n)
}

/// Structural equality over the printed image: one spelling per value means the
/// text is the canonical form, so comparing text is comparing values.
fn same(k: &Kernel, a: Val, b: Val) -> bool {
    let mut ba = print::Buf::new();
    let mut bb = print::Buf::new();
    let sa = match print::to_buf(&k.heap, a, &mut ba) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let sb = match print::to_buf(&k.heap, b, &mut bb) {
        Ok(s) => s,
        Err(_) => return false,
    };
    sa == sb
}

struct Checker {
    failed: u32,
}

impl Checker {
    fn check(&mut self, name: &str, ok: bool) {
        serial::write_str(if ok { "  PASS " } else { "  FAIL " });
        serial::write_str(name);
        serial::write_str("\n");
        if !ok {
            self.failed += 1;
        }
    }
}

fn checks(k: &Kernel) -> u32 {
    let mut c = Checker { failed: 0 };

    serial::write_str("\n[1] the image is text, and text is the image\n");
    let mut src = read::Reader::new(BOOT_IMAGE);
    let forms = match src.all(&k.heap) {
        Ok(f) => f,
        Err(e) => {
            serial::write_str("  reader failed: ");
            serial::write_str(e);
            serial::write_str("\n");
            return 1;
        }
    };
    let nforms = k.heap.list_len(forms);
    serial::write_str("  forms in the boot image: ");
    serial::write_num(nforms as i64);
    serial::write_str("\n");
    c.check("boot image reads as eight forms", nforms == 8);

    // Print the whole program back and read it again: equality of printed text
    // is equality of form. That is the whole claim of homoiconicity, measured.
    let mut buf = print::Buf::new();
    let printed = match print::to_buf(&k.heap, forms, &mut buf) {
        Ok(s) => s,
        Err(e) => {
            serial::write_str("  printer failed: ");
            serial::write_str(e);
            serial::write_str("\n");
            return c.failed + 1;
        }
    };
    // The heap stores symbol names as &'static str, so the re-read must see a
    // 'static view. One static scratch region, no allocator: that is the deal.
    let n = {
        let scratch: &'static mut [u8; 4096] = unsafe { &mut *core::ptr::addr_of_mut!(ROUNDTRIP) };
        let mut i = 0;
        while i < printed.len() && i < scratch.len() {
            scratch[i] = printed.as_bytes()[i];
            i += 1;
        }
        i
    };
    let rt: &'static [u8; 4096] = unsafe { &*core::ptr::addr_of!(ROUNDTRIP) };
    let printed_static: &'static str = unsafe { core::str::from_utf8_unchecked(&rt[..n]) };
    let mut again = read::Reader::new(printed_static);
    let reparsed = again.all(&k.heap).unwrap_or(Val::Int(-1));
    let reparsed_one = k.heap.car(reparsed).unwrap_or(NIL);
    c.check("print -> read yields the same form", same(k, forms, reparsed_one));

    serial::write_str("\n[2] the language runs: recursion, closures, let\n");
    let booted = eval_str(k, BOOT_IMAGE);
    c.check("the boot image evaluates without error", booted.is_ok());
    if let Err(e) = booted {
        serial::write_str("  error: ");
        serial::write_str(e);
        serial::write_str("\n");
    }
    c.check("(fact 10) = 3628800", matches!(eval_str(k, "(fact 10)"), Ok(v) if is_int(v, 3628800)));
    c.check("(fib 15) = 610", matches!(eval_str(k, "(fib 15)"), Ok(v) if is_int(v, 610)));
    c.check("(sq 7) = 49 (closure)", matches!(eval_str(k, "(sq 7)"), Ok(v) if is_int(v, 49)));
    c.check(
        "(let ((a 2) (b 3)) (+ a b)) = 5",
        matches!(eval_str(k, "(let ((a 2) (b 3)) (+ a b))"), Ok(v) if is_int(v, 5)),
    );
    c.check("'plant stays a symbol", matches!(eval_str(k, "'plant"), Ok(Val::Sym(_))));

    serial::write_str("\n[3] the same forms, compiled: bytecode runs the boot image\n");
    let mut cur = forms;
    let mut compiled_err: &'static str = "";
    while let Val::Cons(_) = cur {
        let form = match k.heap.car(cur) {
            Ok(f) => f,
            Err(e) => {
                compiled_err = e;
                break;
            }
        };
        match bytecode::compile(k, form) {
            Ok(ci) => match bytecode::run(k, ci, NIL) {
                Ok(_) => {}
                Err(e) => {
                    compiled_err = e;
                    break;
                }
            },
            Err(e) => {
                compiled_err = e;
                break;
            }
        }
        cur = match k.heap.cdr(cur) {
            Ok(v) => v,
            Err(e) => {
                compiled_err = e;
                break;
            }
        };
    }
    c.check("compiled boot image runs without error", compiled_err.is_empty());
    if !compiled_err.is_empty() {
        serial::write_str("  error: ");
        serial::write_str(compiled_err);
        serial::write_str("\n");
    }
    c.check("compiled (fact 10) = 3628800", compiled_int(k, "(fact 10)", 3628800));
    c.check("compiled (fib 15) = 610", compiled_int(k, "(fib 15)", 610));
    c.check("compiled (sq 7) = 49", compiled_int(k, "(sq 7)", 49));

    serial::write_str("\n[4] state is a form: commit, audit, rollback\n");
    let base = eval_str(k, "base").unwrap_or(NIL);
    let g1 = k.img.commit(base).unwrap_or(0);
    let seven = match k.heap.cons(Val::Int(7), NIL) {
        Ok(v) => v,
        Err(_) => NIL,
    };
    let g2 = k.img.commit(seven).unwrap_or(0);
    c.check("two generations published", g1 > 0 && g2 > g1);
    c.check("root is the newest form", same(k, k.img.root(), seven));
    let g3 = k.img.rollback(g1).unwrap_or(0);
    c.check("rollback republishes the old root", g3 > g2 && same(k, k.img.root(), base));

    serial::write_str("\n[5] authority is a capability, not a number\n");
    let cap = k.img.mint().unwrap_or(0);
    c.check("the image mints a handle", cap != 0);
    let open_sym = sym(k, "open");
    let cap_form = list2(k, open_sym, Val::Cap(cap));
    let opened = eval::eval(k, NIL, cap_form);
    c.check("a held handle opens the root", opened.is_ok());
    let forged_form = list2(k, open_sym, Val::Cap(cap ^ 0x5555));
    let forged = eval::eval(k, NIL, forged_form);
    c.check("a forged handle is refused", forged.is_err());

    serial::write_str("\n[6] speed: tree-walk against bytecode, same forms\n");
    let fib_sym = sym(k, "fib");
    let fib_form = list2(k, fib_sym, Val::Int(12));
    let mark = k.heap.mark();

    // control: one evaluation with no rewind at all. If this differs from the
    // loop below by two orders of magnitude, the loop is measuring the arena,
    // not the interpreter - and that is worth knowing before trusting a number.
    let tc0 = serial::ticks();
    let single = eval::eval(k, NIL, fib_form);
    let tc1 = serial::ticks().saturating_sub(tc0);
    serial::write_str("  control: one (fib 12) without rewind: ");
    serial::write_num((tc1 / 10) as i64);
    serial::write_str(" us (");
    serial::write_str(if matches!(single, Ok(v) if is_int(v, 144)) { "correct" } else { "WRONG" });
    serial::write_str(")\n");

    // tree-walk
    let t0 = serial::ticks();
    let mut acc = NIL;
    let mut iters = 0u64;
    while iters < 50 {
        acc = match eval::eval(k, NIL, fib_form) {
            Ok(v) => v,
            Err(_) => Val::Int(-1),
        };
        k.heap.rewind(mark);
        iters += 1;
    }
    let tw_fib = serial::ticks().saturating_sub(t0);
    c.check("tree-walk (fib 12) = 144", is_int(acc, 144));

    // bytecode
    let fib_ci = bytecode::compile(k, fib_form).unwrap_or(0);
    let mark2 = k.heap.mark();
    let t1 = serial::ticks();
    let mut acc2 = NIL;
    let mut iters2 = 0u64;
    while iters2 < 50 {
        acc2 = match bytecode::run(k, fib_ci, NIL) {
            Ok(v) => v,
            Err(_) => Val::Int(-1),
        };
        k.heap.rewind(mark2);
        iters2 += 1;
    }
    let bc_fib = serial::ticks().saturating_sub(t1);
    c.check("bytecode (fib 12) = 144", is_int(acc2, 144));

    // the same for a one-form workload: what a form costs
    let sum_sym = sym(k, "+");
    let sum_form = list2(k, sum_sym, Val::Int(1));
    let one_two = list2(k, sum_form, Val::Int(2));
    let m3 = k.heap.mark();
    let t2 = serial::ticks();
    let mut n3 = 0u64;
    while n3 < 20_000 {
        let _ = eval::eval(k, NIL, one_two);
        k.heap.rewind(m3);
        n3 += 1;
    }
    let tw_sum = serial::ticks().saturating_sub(t2);
    let sum_ci = bytecode::compile(k, one_two).unwrap_or(0);
    let m4 = k.heap.mark();
    let t3 = serial::ticks();
    let mut n4 = 0u64;
    while n4 < 20_000 {
        let _ = bytecode::run(k, sum_ci, NIL);
        k.heap.rewind(m4);
        n4 += 1;
    }
    let bc_sum = serial::ticks().saturating_sub(t3);

    let calls: u64 = 50 * 465;
    serial::write_str("  (fib 12) x50 = 23k calls\n");
    serial::write_str("    tree-walk : ");
    serial::write_num((tw_fib / 10_000) as i64);
    serial::write_str(" ms, ");
    if tw_fib > 0 {
        serial::write_num((calls * 10_000_000 / tw_fib) as i64);
    }
    serial::write_str(" calls/s\n");
    serial::write_str("    bytecode  : ");
    serial::write_num((bc_fib / 10_000) as i64);
    serial::write_str(" ms, ");
    if bc_fib > 0 {
        serial::write_num((calls * 10_000_000 / bc_fib) as i64);
    }
    serial::write_str(" calls/s\n");

    serial::write_str("  (+ 1 2) x20000\n");
    serial::write_str("    tree-walk : ");
    if tw_sum > 0 {
        serial::write_num((20_000u64 * 10_000_000 / tw_sum) as i64);
    }
    serial::write_str(" forms/s\n");
    serial::write_str("    bytecode  : ");
    if bc_sum > 0 {
        serial::write_num((20_000u64 * 10_000_000 / bc_sum) as i64);
    }
    serial::write_str(" forms/s\n");
    if bc_sum > 0 && tw_sum > 0 {
        serial::write_str("  ratio: ");
        serial::write_num(((tw_sum as u64 * 100) / bc_sum as u64) as i64);
        serial::write_str("% of the tree-walk time\n");
    }
    // Honest criterion: the compiler must win where the work is calls, and
    // must not collapse on a one-form workload (where dispatch dominates).
    c.check("bytecode is faster on call-heavy code", bc_fib < tw_fib);
    c.check("bytecode stays within 20% on a one-form workload", bc_sum <= tw_sum + tw_sum / 5);

    serial::write_str("\n[7] the image on disk: generations survive a reboot\n");
    if !k.blk.ok {
        serial::write_str("  SKIP no block device (add: -drive file=disk.img,format=raw,if=none,id=d0 \\\n");
        serial::write_str("       -device virtio-blk-device,drive=d0)\n");
    } else {
        serial::write_str("  disk capacity: ");
        serial::write_num(k.blk.capacity as i64);
        serial::write_str(" sectors\n");
        match store::save(k) {
            Ok(bytes) => {
                c.check("the root form is written to the disk", bytes > 0);
                let before = k.img.generation();
                match store::load(k) {
                    Ok(Some(_gen)) => {
                        c.check("the image reads back and parses", true);
                        c.check(
                            "what came back is what was saved",
                            same(k, k.img.root(), k.img.gen_at(k.img.count() - 2).root),
                        );
                        let _ = before;
                    }
                    Ok(None) => c.check("the image reads back and parses", false),
                    Err(e) => {
                        serial::write_str("  load error: ");
                        serial::write_str(e);
                        serial::write_str("\n");
                        c.check("the image reads back and parses", false);
                    }
                }
            }
            Err(e) => {
                serial::write_str("  save error: ");
                serial::write_str(e);
                serial::write_str("\n");
                c.check("the root form is written to the disk", false);
            }
        }
    }

    serial::write_str("\n[8] deadlines: the scheduler picks by promise, not by turn\n");
    let spawned = eval_str(
        k,
        r#"(spawn "edge" 4 (lambda () (fib 9)))
(spawn "tight" 12 (lambda () (fib 17)))
(spawn "loose" 300 (lambda () (fib 14)))"#,
    );
    c.check("three tasks spawned, each with its own stack", spawned.is_ok() && sched::sched().n == 3);
    let ran = eval_str(k, "(sched-run)");
    c.check("the preemptive run finished without error", ran.is_ok() && !sched::sched().failed);
    c.check("no task stack ran into the scheduler (.bss canary intact)", sched::stacks_intact());
    let s = sched::sched();
    c.check("the timer fired and the tasks were interrupted", s.ticks > 0);
    c.check(
        "all three ran to completion",
        s.tasks[0].finished && s.tasks[1].finished && s.tasks[2].finished,
    );
    c.check(
        "the earliest deadline ran first, then the next, then the furthest",
        s.n_started == 3 && s.start_order[0] == 0 && s.start_order[1] == 1 && s.start_order[2] == 2,
    );
    c.check(
        "the tight task was preempted more than once",
        s.tasks[1].slices > 1 && s.preemptions > 1,
    );
    c.check(
        "a task that can no longer make its deadline yields to one that can",
        s.n_finished == 3 && s.finish_order[2] == 1 && s.finish_order[1] == 2,
    );
    c.check(
        "one broken promise, counted and named",
        s.misses == 1 && s.tasks[1].missed && !s.tasks[0].missed && !s.tasks[2].missed,
    );
    let mut i = 0;
    while i < s.n {
        let t = s.tasks[i];
        serial::write_str("  ");
        serial::write_str(t.name());
        serial::write_str(": promised ");
        serial::write_num(t.deadline_ms as i64);
        serial::write_str(" ms, took ");
        serial::write_num(t.took_ms as i64);
        serial::write_str(" ms in ");
        serial::write_num(t.slices as i64);
        serial::write_str(" slices -> ");
        serial::write_str(if t.missed { "MISSED" } else { "kept" });
        serial::write_str("\n");
        i += 1;
    }
    serial::write_str("  order started: ");
    let mut j = 0;
    while j < s.n_started {
        serial::write_str(s.tasks[s.start_order[j] as usize].name());
        if j + 1 < s.n_started {
            serial::write_str(" -> ");
        }
        j += 1;
    }
    serial::write_str("\n  order finished: ");
    j = 0;
    while j < s.n_finished {
        serial::write_str(s.tasks[s.finish_order[j] as usize].name());
        if j + 1 < s.n_finished {
            serial::write_str(" -> ");
        }
        j += 1;
    }
    serial::write_str("\n  timer ticks: ");
    serial::write_num(s.ticks as i64);
    serial::write_str(", context switches: ");
    serial::write_num(s.preemptions as i64);
    serial::write_str(", decisions by deadline: ");
    serial::write_num(s.by_deadline as i64);
    serial::write_str("\n");

    // (b) a broken contract as a decision: cancel
    sched::reset();
    let _ = eval_str(k, "(policy 'cancel)");
    let gen_before = k.img.generation();
    let sp2 = eval_str(k, r#"(spawn "doomed" 1 (lambda () (fib 17)))"#);
    let ran2 = eval_str(k, "(sched-run)");
    let s2 = sched::sched();
    c.check(
        "cancel: a task that missed is stopped, not just counted",
        sp2.is_ok() && ran2.is_ok() && s2.tasks[0].cancelled && !s2.tasks[0].finished,
    );
    c.check(
        "cancel: it was dropped close to its deadline, not after finishing",
        s2.cancelled == 1 && s2.tasks[0].slices < 6 && s2.tasks[0].took_ms == 0,
    );
    c.check(
        "cancel: the outcome was published as a generation",
        k.img.generation() == gen_before + 1 && verdict_count(k, "cancelled") == 1,
    );

    // (c) a broken contract as a second chance: one retry, eight times the budget
    sched::reset();
    let _ = eval_str(k, "(policy 'retry)");
    let sp3 = eval_str(k, r#"(spawn "retry-me" 1 (lambda () (fib 14)))"#);
    let ran3 = eval_str(k, "(sched-run)");
    let s3 = sched::sched();
    c.check(
        "retry: the task ran twice - the second time with a bigger budget",
        sp3.is_ok() && ran3.is_ok() && s3.retries == 1 && s3.tasks[0].runs == 2,
    );
    c.check(
        "retry: the second budget was enough, so the promise was kept",
        s3.tasks[0].finished && !s3.tasks[0].missed && s3.tasks[0].budget_ms == 8,
    );
    c.check(
        "retry: the report says so, and it is readable as a form",
        verdict_count(k, "retried") == 1 || verdict_count(k, "kept") == 1,
    );
    serial::write_str("  last report (the root, printed): ");
    if let Ok(rendered) = eval_str(k, "(print (root))") {
        let _ = rendered;
    }
    serial::write_str("\n");
    let _ = eval_str(k, "(policy 'keep)");

    serial::write_str("\n[9] what the machine is made of\n");
    serial::write_str("  generations ");
    serial::write_num(k.img.count() as i64);
    serial::write_str(" (root ");
    serial::write_num(k.img.generation() as i64);
    serial::write_str(", parent index ");
    serial::write_num(k.img.gen_at(k.img.count() - 1).parent);
    serial::write_str("), capabilities ");
    serial::write_num(k.img.caps_count() as i64);
    serial::write_str("\n  cons cells ");
    serial::write_num(k.heap.ncells() as i64);
    serial::write_str(", symbols ");
    serial::write_num(k.heap.nsyms() as i64);
    serial::write_str(", closures ");
    serial::write_num(k.heap.nclosures() as i64);
    serial::write_str(", code blocks ");
    serial::write_num(k.ncodes() as i64);
    serial::write_str(", constants ");
    serial::write_num(k.nconsts() as i64);
    serial::write_str("\n");

    serial::write_str("\n[10] a guest: a static Linux-ABI ELF in U-mode\n");
    let elf: &[u8] = include_bytes!("../assets/hello.elf");
    match user::load(elf) {
        Ok(l) => {
            serial::write_str("  elf: ");
            serial::write_num(l.segments as i64);
            serial::write_str(" segments, ");
            serial::write_num(l.bytes as i64);
            serial::write_str(" bytes, entry ");
            serial::write_num(l.entry as i64);
            serial::write_str("\n");
            c.check(
                "the guest ELF parses: RISC-V, ET_EXEC, segments inside the window",
                l.segments > 0 && l.entry == 0x8400_0000,
            );
        }
        Err(e) => {
            serial::write_str("  elf rejected: ");
            serial::write_str(e);
            serial::write_str("\n");
            c.check("the guest ELF parses", false);
        }
    }
    let gen0 = k.img.generation();
    match user::run(k, elf) {
        Ok((code, wrote)) => {
            c.check(
                "the guest ran in U-mode and its output went through write(2)",
                wrote == 69,
            );
            c.check("the guest's exit code came back to the kernel", code == 7);
            c.check("every syscall was served by the kernel", user::syscalls() == 3);
        }
        Err(e) => {
            serial::write_str("  guest could not start: ");
            serial::write_str(e);
            serial::write_str("\n");
            c.check("the guest ran", false);
        }
    }
    // the guest's run becomes a value, like everything else here
    {
        let tag = k.heap.intern("guest").unwrap_or(0);
        let k_elf = k.heap.intern("elf").unwrap_or(0);
        let k_exit = k.heap.intern("exit").unwrap_or(0);
        let k_calls = k.heap.intern("syscalls").unwrap_or(0);
        let a = k.heap.cons(Val::Int(elf.len() as i64), NIL).unwrap_or(NIL);
        let a = k.heap.cons(Val::Sym(k_elf), a).unwrap_or(NIL);
        let b = k.heap.cons(Val::Int(user::last_exit()), a).unwrap_or(NIL);
        let b = k.heap.cons(Val::Sym(k_exit), b).unwrap_or(NIL);
        let c2 = k.heap.cons(Val::Int(user::syscalls() as i64), b).unwrap_or(NIL);
        let c2 = k.heap.cons(Val::Sym(k_calls), c2).unwrap_or(NIL);
        let form = k.heap.cons(Val::Sym(tag), c2).unwrap_or(NIL);
        let _ = k.img.commit(form);
    }
    c.check(
        "the guest's run is published as a generation",
        k.img.generation() == gen0 + 1,
    );
    serial::write_str("  timer ticks taken in U-mode during the guest: ");
    serial::write_num(user::guest_ticks() as i64);
    serial::write_str("\n");
    serial::write_str("  root now: ");
    let _ = eval_str(k, "(print (root))");
    serial::write_str("\n");

    serial::write_str("\n[11] isolation: Sv39 stops a guest that writes outside its window\n");
    c.check(
        "satp is in Sv39 mode (8) with the kernel page table",
        mmu::mode() == 8,
    );
    let bad: &[u8] = include_bytes!("../assets/bad.elf");
    let code_before = unsafe { core::ptr::read_volatile(0x8020_0000 as *const u64) };
    match user::run(k, bad) {
        Ok((code, wrote)) => {
            let code_after = unsafe { core::ptr::read_volatile(0x8020_0000 as *const u64) };
            serial::write_str("  hostile guest: exit=");
            serial::write_num(code);
            serial::write_str(", faults=");
            serial::write_num(user::faults() as i64);
            serial::write_str(", scause=");
            serial::write_num(user::last_fault_cause() as i64);
            serial::write_str(", stval=");
            serial::write_num(user::last_fault_stval() as i64);
            serial::write_str("\n");
            c.check(
                "the guest's store to 0x80200000 trapped (store page fault, stval=0x80200000)",
                code == -2
                    && wrote == 0
                    && user::faults() == 1
                    && user::last_fault_cause() == 15
                    && user::last_fault_stval() == 0x8020_0000,
            );
            c.check(
                "the kernel's own code at 0x80200000 is unchanged",
                code_before == code_after && code_before != 0,
            );
            c.check(
                "the kernel is alive on its own page table after the trap",
                mmu::mode() == 8 && user::last_exit() == -2,
            );
        }
        Err(e) => {
            serial::write_str("  hostile guest could not start: ");
            serial::write_str(e);
            serial::write_str("\n");
            c.check("the hostile guest ran and trapped", false);
        }
    }

    serial::write_str("\n[12] U-mode preemption: timer in U-mode, context switch, EDF over processes\n");
    sched::reset();
    let _ = eval_str(k, "(policy 'cancel)");
    let spin_elf: &[u8] = include_bytes!("../assets/spin.elf");
    let hello_elf: &[u8] = include_bytes!("../assets/hello.elf");
    let bad_elf: &[u8] = include_bytes!("../assets/bad.elf");
    let base_pool = mmu::pool_used();
    let g1 = sched::sched().spawn_guest("spin", 2, spin_elf, 0x8480_0000);
    let g2 = sched::sched().spawn_guest("hello", 50, hello_elf, 0x8500_0000);
    let g3 = sched::sched().spawn_guest("bad", 100, bad_elf, 0x84e0_0000);
    let sp4 = eval_str(k, r#"(spawn "kern" 200 (lambda () (fib 8)))"#);
    c.check(
        "three U-mode guests and one S-mode task fit MAX_TASKS=4",
        g1.is_ok() && g2.is_ok() && g3.is_ok() && sp4.is_ok() && sched::sched().n == 4,
    );
    let ran = eval_str(k, "(sched-run)");
    {
        let s = sched::sched();
        c.check(
            "the mixed preemptive run finished without error",
            ran.is_ok() && !s.failed,
        );
        c.check(
            "no task stack ran into the scheduler (canary intact)",
            sched::stacks_intact(),
        );
        c.check(
            "the timer trapped from U-mode and the kernel kept ticking",
            s.user_ticks > 0 && s.ticks >= s.user_ticks,
        );
        c.check(
            "the busy U-mode guest was interrupted by the timer more than once",
            s.tasks[0].is_guest && s.tasks[0].slices > 1,
        );
        c.check(
            "the scheduler switched contexts between U-mode tasks and the S-mode task",
            s.switches >= 2 && s.n_started == 4 && s.start_order[0] == 0 && s.start_order[1] == 1,
        );
        c.check(
            "EDF ran the guests by deadline, then the S-mode task",
            s.start_order[2] == 2 && s.start_order[3] == 3 && s.by_deadline >= 1,
        );
        c.check(
            "the hello guest exited normally with its own exit code and counters",
            s.tasks[1].is_guest
                && s.tasks[1].finished
                && !s.tasks[1].cancelled
                && s.tasks[1].exit_code == 7
                && s.tasks[1].wrote == 69
                && s.tasks[1].syscalls == 3,
        );
        c.check(
            "the infinite U-mode loop was stopped at its deadline (cancel)",
            s.tasks[0].cancelled && !s.tasks[0].finished && s.cancelled == 1,
        );
        c.check(
            "the hostile guest trapped (store page fault) without taking the kernel down",
            s.tasks[2].finished
                && s.tasks[2].exit_code == -2
                && s.tasks[2].faults == 1
                && s.tasks[2].last_cause == 15
                && s.tasks[2].last_stval == 0x8020_0000
                && mmu::mode() == 8,
        );
        c.check(
            "the S-mode task still ran under the same EDF scheduler",
            !s.tasks[3].is_guest
                && s.tasks[3].finished
                && !s.tasks[3].missed
                && s.tasks[3].runs == 1,
        );
        c.check(
            "all guest page tables and window pages were released",
            mmu::pool_used() == base_pool
                && base_pool == mmu::kernel_pages()
                && user::live_guest_pages() == 0,
        );
        c.check(
            "the report generation names the cancel and the guest fault",
            verdict_count(k, "cancelled") == 1 && verdict_count(k, "faulted") == 1,
        );
        let mut gi = 0;
        while gi < s.n {
            let t = s.tasks[gi];
            serial::write_str("  ");
            serial::write_str(t.name());
            serial::write_str(if t.is_guest { " (U-mode)" } else { " (S-mode)" });
            serial::write_str(": promised ");
            serial::write_num(t.deadline_ms as i64);
            serial::write_str(" ms, ");
            serial::write_num(t.slices as i64);
            serial::write_str(" slices, exit ");
            serial::write_num(t.exit_code as i64);
            serial::write_str(if t.cancelled {
                " -> CANCELLED\n"
            } else if t.is_guest && t.finished && t.exit_code == -2 {
                " -> FAULTED\n"
            } else if t.missed {
                " -> MISSED\n"
            } else {
                " -> kept\n"
            });
            gi += 1;
        }
        serial::write_str("  timer ticks: ");
        serial::write_num(s.ticks as i64);
        serial::write_str(", from U-mode: ");
        serial::write_num(s.user_ticks as i64);
        serial::write_str(", context switches: ");
        serial::write_num(s.switches as i64);
        serial::write_str(", page-table pool: ");
        serial::write_num(mmu::pool_used() as i64);
        serial::write_str("/");
        serial::write_num(mmu::pool_capacity() as i64);
        serial::write_str(" used, window pages live: ");
        serial::write_num(user::live_guest_pages() as i64);
        serial::write_str(", released so far: ");
        serial::write_num(user::released_pages() as i64);
        serial::write_str("\n");
    }
    // No leak: after release, the same address range is usable again.
    sched::reset();
    let _ = eval_str(k, "(policy 'keep)");
    let again = sched::sched().spawn_guest("hello2", 50, hello_elf, 0x8500_0000);
    let ran1 = eval_str(k, "(sched-run)");
    {
        let s = sched::sched();
        c.check(
            "a new guest reuses the released page range and exits normally (no leak)",
            again.is_ok()
                && ran1.is_ok()
                && s.tasks[0].is_guest
                && s.tasks[0].finished
                && s.tasks[0].exit_code == 7
                && mmu::pool_used() == mmu::kernel_pages()
                && user::live_guest_pages() == 0,
        );
    }
    let _ = eval_str(k, "(policy 'keep)");
    serial::write_str("  reuse: a second hello in the same window range after release\n");

    serial::write_str("\n[13] Linux ABI: argv/envp/auxv and a musl-static T1 guest in U-mode\n");
    let linux_elf: &[u8] = include_bytes!("../assets/linux_hello.elf");
    match user::load(linux_elf) {
        Ok(l) => {
            serial::write_str("  elf: ");
            serial::write_num(l.segments as i64);
            serial::write_str(" segments, ");
            serial::write_num(l.bytes as i64);
            serial::write_str(" bytes, entry ");
            serial::write_num(l.entry as i64);
            serial::write_str(", ends ");
            serial::write_num(l.end as i64);
            serial::write_str("\n");
            c.check(
                "the musl-static ELF parses: RISC-V, ET_EXEC, inside the 16 MiB window",
                l.segments >= 2
                    && l.entry >= mmu::GUEST_BASE as u64
                    && l.entry < mmu::GUEST_TOP as u64
                    && l.end <= mmu::GUEST_TOP,
            );
        }
        Err(e) => {
            serial::write_str("  elf rejected: ");
            serial::write_str(e);
            serial::write_str("\n");
            c.check("the musl-static ELF parses", false);
        }
    }
    serial::write_str("eikon: linux-abi stdout begin\n");
    let linux_run = user::run_with(k, linux_elf, &["linux-hello"], &["EIKON_ABI=1"]);
    serial::write_str("eikon: linux-abi stdout end\n");
    match linux_run {
        Ok((code, wrote)) => {
            let st = user::last_linux();
            serial::write_str("  T1 guest: exit=");
            serial::write_num(code);
            serial::write_str(", wrote=");
            serial::write_num(wrote as i64);
            serial::write_str(", syscalls=");
            serial::write_num(user::syscalls() as i64);
            serial::write_str(", faults=");
            serial::write_num(user::faults() as i64);
            serial::write_str(", auxv_entries=");
            serial::write_num(st.aux_entries as i64);
            serial::write_str(", unknown=");
            serial::write_num(st.unknown as i64);
            serial::write_str("\n");
            c.check(
                "T1 musl-static guest ran in U-mode and exited with code 42",
                code == 42 && wrote > 200 && user::faults() == 0,
            );
            c.check(
                "T1 auxv is complete with a real AT_RANDOM (16 bytes, nonzero, not constant)",
                st.aux_ok && st.aux_entries >= 18 && st.random_ok,
            );
            c.check(
                "T1 entry stack is 16-byte aligned and carries argc=1, envp=1",
                st.sp_aligned && st.argc == 1 && st.envc == 1,
            );
            c.check(
                "T1 syscalls were all served; only the deliberate nr 999 probe returned -ENOSYS",
                st.unknown == 1 && st.last_unknown == 999 && user::syscalls() > 30,
            );
        }
        Err(e) => {
            serial::write_str("  T1 guest could not start: ");
            serial::write_str(e);
            serial::write_str("\n");
            c.check("T1 musl-static guest ran", false);
        }
    }

    c.failed
}

/// Compile a source string and run it on the VM; compare with the expected int.
fn compiled_int(k: &Kernel, src: &'static str, want: i64) -> bool {
    let mut r = read::Reader::new(src);
    let forms = match r.all(&k.heap) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let form = match k.heap.car(forms) {
        Ok(f) => f,
        Err(_) => return false,
    };
    match bytecode::compile(k, form) {
        Ok(ci) => matches!(bytecode::run(k, ci, NIL), Ok(v) if is_int(v, want)),
        Err(_) => false,
    }
}

fn list2(k: &Kernel, a: Val, b: Val) -> Val {
    match k.heap.cons(b, NIL) {
        Ok(tail) => match k.heap.cons(a, tail) {
            Ok(v) => v,
            Err(_) => NIL,
        },
        Err(_) => NIL,
    }
}

const REPL_BUF: usize = 512;

/// The shell is not a separate program: it reads a line, reads forms out of it,
/// evaluates them, prints the form back. Same reader, same printer, same
/// evaluator as the boot image - that is what "the language is the interface"
/// means in practice.
fn repl(k: &Kernel) -> ! {
    static mut SOURCE: [u8; REPL_BUF] = [0; REPL_BUF];
    // The input line lives on the stack; the heap's symbols are &'static str, so
    // the text handed to the reader lives in one static region, written only
    // between evaluations.
    let mut line = [0u8; REPL_BUF];
    let mut len = 0usize;

    serial::write_str("\neikon repl. type forms; (quit) leaves.\n> ");
    loop {
        match serial::try_read() {
            Some(b'\r') | Some(b'\n') => {
                serial::write_str("\n");
                if len > 0 {
                    let src: &'static mut [u8; REPL_BUF] =
                        unsafe { &mut *core::ptr::addr_of_mut!(SOURCE) };
                    let mut i = 0;
                    while i < len {
                        src[i] = line[i];
                        i += 1;
                    }
                    let text: &'static str = unsafe { core::str::from_utf8_unchecked(&src[..len]) };
                    if text.trim() == "(quit)" {
                        serial::write_str("bye. root is generation ");
                        serial::write_num(k.img.generation() as i64);
                        serial::write_str("\n");
                        loop {
                            core::hint::spin_loop();
                        }
                    }
                    match eval_str(k, text) {
                        Ok(v) => {
                            serial::write_str("=> ");
                            let mut buf = print::Buf::new();
                            match print::to_buf(&k.heap, v, &mut buf) {
                                Ok(t) => serial::write_str(t),
                                Err(e) => serial::write_str(e),
                            }
                            serial::write_str("\n");
                        }
                        Err(e) => {
                            serial::write_str("! ");
                            serial::write_str(e);
                            serial::write_str("\n");
                        }
                    }
                    len = 0;
                }
                serial::write_str("> ");
            }
            Some(b'\x08') | Some(b'\x7f') => {
                if len > 0 {
                    len -= 1;
                    serial::write_str("\u{8} \u{8}");
                }
            }
            Some(b) => {
                if len < REPL_BUF - 1 {
                    line[len] = b;
                    len += 1;
                    serial::write_byte(b); // echo
                }
            }
            // Busy poll on purpose: `wfi` with no enabled interrupt parks the
            // hart forever, and the REPL would never wake up to read again.
            None => core::hint::spin_loop(),
        }
    }
}

#[no_mangle]
pub extern "C" fn kernel_main(hartid: usize, _dtb: usize) -> ! {
    serial::init();
    serial::write_str("\n");
    serial::write_str("eikon 0.1.0 - a homoiconic kernel\n");
    serial::write_str("the image is the program; the program is the image\n");
    serial::write_str("hart ");
    serial::write_num(hartid as i64);
    serial::write_str(", riscv64, Sv39 mmu, no allocator, no crates\n");

    let k = unsafe { &mut *core::ptr::addr_of_mut!(KERNEL) };
    // fixed seed on purpose: the same boot must produce the same image
    k.img.set_secret(0x5eed_1234_abcd_9876 ^ (hartid as u64));

    // Build the Sv39 tables and turn the MMU on before touching devices: the
    // kernel is identity-mapped, so every physical address used below stays
    // valid as a virtual address. The host build compiles no `mmu` module at
    // all - there is no MMU on a Linux process.
    mmu::init();
    serial::write_str("mmu: Sv39 on, satp mode = ");
    serial::write_num(mmu::mode() as i64);
    serial::write_str(" (kernel identity-mapped)\n");

    k.set_blk(virtio::Blk::init());
    if k.blk.ok {
        serial::write_str("virtio-blk: ");
        serial::write_num(k.blk.capacity as i64);
        serial::write_str(" sectors\n");
        match store::load(k) {
            Ok(Some(gen)) => {
                serial::write_str("image restored from disk: generation ");
                serial::write_num(gen as i64);
                serial::write_str("\n");
            }
            Ok(None) => serial::write_str("disk has no image yet\n"),
            Err(e) => {
                serial::write_str("disk image unreadable: ");
                serial::write_str(e);
                serial::write_str("\n");
            }
        }
    } else {
        serial::write_str("virtio-blk: not present (booting without a disk)\n");
        virtio::Blk::probe();
    }

    serial::write_str("\n=== boot self-test ===\n");
    let failed = checks(k);

    serial::write_str("\n=== ");
    serial::write_str(if failed == 0 { "PASS" } else { "FAIL" });
    serial::write_str(" (failures: ");
    serial::write_num(failed as i64);
    serial::write_str(") ===\n\n");
    serial::write_str("root is generation ");
    serial::write_num(k.img.generation() as i64);
    serial::write_str("\n");
    repl(k)
}
