// eikon: a guest program. A static RISC-V ELF that speaks the Linux syscall ABI
// by number, loaded into the guest window and run in U-mode under its own Sv39
// address space.
//
// Two ways to run a guest, one machine underneath:
//   * `run` - the synchronous single guest: enter U-mode, serve its traps,
//     come back with (exit code, bytes written). Used by the self-test for
//     the ABI and the isolation proof.
//   * `sched::spawn_guest` - a U-mode task in the preemptive EDF scheduler:
//     its own kernel stack, its own page table, its frame saved in `sched::Task`
//     on every timer tick, its own counters. A spinning guest is preempted by
//     the same 1 ms tick that preempts an interpreter task.
//
// Isolation is hardware: the guest address space has the kernel identity map
// supervisor-only (U=0), and inside the 16 MiB guest window only the pages the
// loader mapped for the ELF segments and the stack exist, with U=1. A store or
// load outside them traps (scause 13/15), the kernel prints the fault and
// resumes (or the task is marked dead and its pages freed); the guest's run
// ends with exit code -2. The loader is no longer the boundary - the MMU is.
//
// What makes the syscall path work at all: an `ecall` from U-mode traps to
// S-mode as scause 8 (verified against OpenSBI in QEMU). An `ecall` from S-mode
// would go to machine mode instead, which is why the guest has to be in U.

use crate::image::Kernel;
use crate::mmu;

pub use crate::mmu::{GUEST_BASE as USER_BASE, GUEST_TOP as USER_STACK_TOP};

const PAGE: usize = mmu::PAGE_SIZE;
const MAX_GUEST_PAGES: usize = 128;

const SSTATUS_SPIE: u64 = 1 << 5;
const SSTATUS_SUM: u64 = 1 << 18;

/// Where the trampoline must return after the synchronous guest ends, and on
/// which stack. Filled in by the asm block in `run`, read by the trap handler.
/// The kernel's own trap frame, saved by the trampoline when we deliberately
/// trap to enter the guest. Returning it is how the guest comes back: sepc and
/// every register are already exactly where they were.
static mut KSP: u64 = 0;
static mut ENTERING: bool = false;
static mut USR_ENTRY: u64 = 0;
static mut USR_SP: u64 = 0;

static mut RUNNING: bool = false;
static mut EXIT_CODE: i64 = -1;
static mut WROTE: usize = 0;
static mut SYSCALLS: u64 = 0;
static mut FAULTS: u64 = 0;
static mut LAST_CAUSE: u64 = 0;
static mut LAST_STVAL: u64 = 0;
static mut GUEST_TICKS: u64 = 0;

struct PageList {
    pages: [mmu::GuestPage; MAX_GUEST_PAGES],
    n: usize,
}

impl PageList {
    fn new() -> Self {
        PageList {
            pages: [mmu::GuestPage { va: 0, perms: 0 }; MAX_GUEST_PAGES],
            n: 0,
        }
    }

    fn add(&mut self, va: usize, perms: u64) -> Result<(), &'static str> {
        if self.n >= MAX_GUEST_PAGES {
            return Err("ENOMEM: too many guest pages");
        }
        self.pages[self.n] = mmu::GuestPage { va, perms };
        self.n += 1;
        Ok(())
    }

    fn slice(&self) -> &[mmu::GuestPage] {
        &self.pages[..self.n]
    }
}

pub struct Loaded {
    pub entry: u64,
    pub segments: usize,
    pub bytes: usize,
}

/// A guest address space ready to run. `root` is the pool index; `release`
/// gives back both the page table and the window pages (marked as free).
pub struct Prepared {
    pub entry: u64,
    pub root: usize,
}

fn rd16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn rd32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn rd64(b: &[u8], off: usize) -> u64 {
    let mut v = 0u64;
    let mut i = 0;
    while i < 8 {
        v |= (b[off + i] as u64) << (8 * i);
        i += 1;
    }
    v
}

/// Copy PT_LOAD segments to their physical addresses. No relocations, no
/// interpreter, no dynamic linker: a static ELF pinned where it will run.
/// The guest window is identity-mapped, so p_vaddr is both the guest virtual
/// address and the physical address of its backing page.
pub fn load(elf: &[u8]) -> Result<Loaded, &'static str> {
    let mut pages = PageList::new();
    load_into(elf, &mut pages)
}

fn load_into(elf: &[u8], pages: &mut PageList) -> Result<Loaded, &'static str> {
    if elf.len() < 64 {
        return Err("ENOEXEC: shorter than an ELF header");
    }
    if &elf[0..4] != b"\x7fELF" {
        return Err("ENOEXEC: bad magic");
    }
    if elf[4] != 2 {
        return Err("ENOEXEC: not ELF64");
    }
    if elf[5] != 1 {
        return Err("ENOEXEC: not little-endian");
    }
    if rd16(elf, 18) != 243 {
        return Err("ENOEXEC: not a RISC-V binary");
    }
    if rd16(elf, 16) != 2 {
        return Err("ENOEXEC: not ET_EXEC");
    }
    let entry = rd64(elf, 24);
    let phoff = rd64(elf, 32) as usize;
    let phentsize = rd16(elf, 54) as usize;
    let phnum = rd16(elf, 56) as usize;
    if phnum == 0 || phentsize < 56 || phoff + phnum * phentsize > elf.len() {
        return Err("ENOEXEC: bad program headers");
    }

    let mut segments = 0;
    let mut bytes = 0;
    let mut i = 0;
    while i < phnum {
        let ph = phoff + i * phentsize;
        let p_type = rd32(elf, ph);
        if p_type == 1 {
            // PT_LOAD
            let off = rd64(elf, ph + 8) as usize;
            let vaddr = rd64(elf, ph + 16) as usize;
            let filesz = rd64(elf, ph + 32) as usize;
            let memsz = rd64(elf, ph + 40) as usize;
            if off + filesz > elf.len() || memsz < filesz {
                return Err("ENOEXEC: segment outside the file");
            }
            if vaddr < USER_BASE || vaddr + memsz > USER_STACK_TOP {
                return Err("ENOEXEC: segment outside the guest window");
            }
            let p_flags = rd32(elf, ph + 4);
            let mut perms = 0u64;
            if p_flags & 4 != 0 {
                perms |= mmu::PTE_R;
            }
            if p_flags & 2 != 0 {
                perms |= mmu::PTE_R | mmu::PTE_W;
            }
            if p_flags & 1 != 0 {
                perms |= mmu::PTE_X;
            }
            if perms == 0 {
                perms = mmu::PTE_R;
            }
            let first = vaddr & !(PAGE - 1);
            let last = (vaddr + memsz + PAGE - 1) & !(PAGE - 1);
            let mut va = first;
            while va < last {
                pages.add(va, perms)?;
                va += PAGE;
            }
            let dst = mmu::phys_to_virt(mmu::virt_to_phys(vaddr)) as *mut u8;
            unsafe {
                core::ptr::copy_nonoverlapping(elf.as_ptr().add(off), dst, filesz);
                core::ptr::write_bytes(dst.add(filesz), 0, memsz - filesz);
            }
            segments += 1;
            bytes += memsz;
        }
        i += 1;
    }
    if segments == 0 {
        return Err("ENOEXEC: nothing to load");
    }
    Ok(Loaded { entry, segments, bytes })
}

// ---- the live guest registry ------------------------------------------
//
// Two guests must not share physical pages inside the 16 MiB window. The
// registry checks that before a load touches memory, and `release_guest`
// marks the pages free again, so a second guest can reuse the same addresses
// after the first one exits. This is the honest boundary: without per-process
// address spaces, disjoint virtual ranges are what keeps two guests apart.

#[derive(Clone, Copy)]
struct LiveSlot {
    active: bool,
    root: usize,
    n: usize,
    vas: [usize; MAX_GUEST_PAGES],
}

impl LiveSlot {
    const fn empty() -> Self {
        LiveSlot {
            active: false,
            root: 0,
            n: 0,
            vas: [0; MAX_GUEST_PAGES],
        }
    }
}

static mut LIVE: [LiveSlot; crate::sched::MAX_TASKS] =
    [const { LiveSlot::empty() }; crate::sched::MAX_TASKS];
static mut RELEASED_PAGES: u64 = 0;

unsafe fn pages_overlap(pages: &PageList) -> bool {
    let live = &*core::ptr::addr_of!(LIVE);
    let mut s = 0;
    while s < crate::sched::MAX_TASKS {
        if live[s].active {
            let mut i = 0;
            while i < live[s].n {
                let mut j = 0;
                while j < pages.n {
                    if live[s].vas[i] == pages.pages[j].va {
                        return true;
                    }
                    j += 1;
                }
                i += 1;
            }
        }
        s += 1;
    }
    false
}

unsafe fn register_live(root: usize, pages: &PageList) -> Result<(), &'static str> {
    let live = &mut *core::ptr::addr_of_mut!(LIVE);
    let mut s = 0;
    while s < crate::sched::MAX_TASKS {
        if !live[s].active {
            live[s].active = true;
            live[s].root = root;
            live[s].n = pages.n;
            let mut i = 0;
            while i < pages.n {
                live[s].vas[i] = pages.pages[i].va;
                i += 1;
            }
            return Ok(());
        }
        s += 1;
    }
    Err("ENOSPC: too many live guests")
}

/// Free a guest's window pages (the registry entry) and its page-table pages.
/// The caller must have switched satp back to the kernel page table first.
pub fn release_guest(root: usize) {
    unsafe {
        let live = &mut *core::ptr::addr_of_mut!(LIVE);
        let mut s = 0;
        while s < crate::sched::MAX_TASKS {
            if live[s].active && live[s].root == root {
                live[s].active = false;
                RELEASED_PAGES += live[s].n as u64;
                live[s].n = 0;
            }
            s += 1;
        }
    }
    crate::mmu::free_guest(root);
}

/// Pages currently held by live guests inside the 16 MiB window.
pub fn live_guest_pages() -> usize {
    unsafe {
        let live = &*core::ptr::addr_of!(LIVE);
        let mut n = 0;
        let mut s = 0;
        while s < crate::sched::MAX_TASKS {
            if live[s].active {
                n += live[s].n;
            }
            s += 1;
        }
        n
    }
}

/// Pages ever released by guests (monotone; proves reuse is real).
pub fn released_pages() -> u64 {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(RELEASED_PAGES)) }
}

/// Load the ELF into a range of the window, map its pages plus one stack page,
/// and build a fresh Sv39 address space with its own pool pages.
pub fn prepare(elf: &[u8], stack_top: u64) -> Result<Prepared, &'static str> {
    let st = stack_top as usize;
    if st < USER_BASE + PAGE || st > USER_STACK_TOP || st & (PAGE - 1) != 0 {
        return Err("EINVAL: bad guest stack top");
    }
    let mut pages = PageList::new();
    let l = load_into(elf, &mut pages)?;
    pages.add(st - PAGE, mmu::PTE_R | mmu::PTE_W)?;
    unsafe {
        if pages_overlap(&pages) {
            return Err("EBUSY: guest pages overlap a live guest");
        }
    }
    let root = mmu::build_guest(pages.slice())?;
    if let Err(e) = unsafe { register_live(root, &pages) } {
        crate::mmu::free_guest(root);
        return Err(e);
    }
    Ok(Prepared { entry: l.entry, root })
}

fn frame_get(sp: u64, off: usize) -> u64 {
    unsafe { core::ptr::read_volatile((sp as usize + off) as *const u64) }
}

fn frame_set(sp: u64, off: usize, v: u64) {
    unsafe { core::ptr::write_volatile((sp as usize + off) as *mut u64, v) };
}

/// Build a U-mode frame on a task's kernel stack. The trampoline restores the
/// registers, sets SPP=0/SPIE=1 (interrupts on in U-mode), loads sp from the
/// saved-user-sp slot and `sret`s into the guest. sscratch on the way back is
/// `frame + FRAME`, the stack top the next user trap will land on.
pub fn new_guest_frame(kstack_top: usize, entry: u64, user_sp: u64) -> usize {
    let sp = kstack_top - crate::trap::FRAME;
    unsafe {
        core::ptr::write_bytes(sp as *mut u8, 0, crate::trap::FRAME);
    }
    frame_set(sp as u64, 240, entry);
    frame_set(sp as u64, 248, SSTATUS_SPIE | SSTATUS_SUM);
    frame_set(sp as u64, crate::trap::FRAME_SP, user_sp);
    sp
}

/// Build the frame that takes us back to S-mode: same trick as a fresh task,
/// with sepc pointing at the label right after the `sret` in `run`.
fn back_to_kernel(code: i64) -> u64 {
    unsafe {
        EXIT_CODE = code;
        RUNNING = false;
        core::ptr::read_volatile(core::ptr::addr_of!(KSP))
    }
}

/// Called from the trap handler for the trap we raise on purpose to enter the
/// synchronous guest. The kernel's context is already saved on its own stack
/// by the trampoline; the U-mode frame is built well below it on the same
/// stack (the handler's own locals live between the two), and sscratch is
/// pointed at the frame top so the guest's first trap lands there.
pub fn enter_guest() -> u64 {
    let entry = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(USR_ENTRY)) };
    let usp = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(USR_SP)) };
    unsafe {
        ENTERING = false;
    }
    let ksp = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(KSP)) };
    let base = ksp - 4096;
    unsafe {
        core::ptr::write_bytes(base as *mut u8, 0, crate::trap::FRAME);
    }
    frame_set(base, 240, entry); // sepc: the guest's first instruction
    frame_set(base, 248, SSTATUS_SPIE | SSTATUS_SUM); // SPP=0 -> U-mode
    frame_set(base, crate::trap::FRAME_SP, usp);
    let top = base + crate::trap::FRAME as u64;
    unsafe {
        core::arch::asm!("csrw sscratch, {}", in(reg) top, options(nostack, nomem));
    }
    base
}

pub fn entering() -> bool {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(ENTERING)) }
}

pub fn save_kernel_frame(sp: u64) {
    unsafe { KSP = sp };
    // sepc points *at* the trap we raised; step over it, or the kernel resumes
    // by executing the same instruction again. The step is 2 or 4 bytes: with
    // the C extension `unimp` assembles to the compressed `c.unimp`, and a
    // blind `+4` lands in the middle of the next instruction.
    let sepc = frame_get(sp, 240) as usize;
    let insn = unsafe { core::ptr::read_volatile(sepc as *const u16) };
    let step = if insn & 3 == 3 { 4 } else { 2 };
    frame_set(sp, 240, (sepc + step) as u64);
}

fn write_user(buf: usize, len: usize) -> isize {
    if buf == 0 || len == 0 || len > 1 << 20 {
        return -14; // EFAULT, honestly: we do not trust the pointer
    }
    // The kernel must not read wherever the guest points: only mapped pages
    // with U=1 inside the guest window are legitimate.
    if !mmu::user_range_ok(buf, len) {
        return -14;
    }
    let bytes = unsafe { core::slice::from_raw_parts(buf as *const u8, len) };
    match core::str::from_utf8(bytes) {
        Ok(s) => crate::serial::write_str(s),
        Err(_) => {
            // not text: print as hex so the guest's bytes are still visible
            for b in bytes {
                crate::serial::write_str("\\x");
                serial_hex(*b);
            }
        }
    }
    len as isize
}

fn write_out(buf: usize, len: usize) -> isize {
    let r = write_user(buf, len);
    if r > 0 {
        unsafe {
            WROTE += r as usize;
        }
    }
    r
}

fn serial_hex(b: u8) {
    const D: &[u8; 16] = b"0123456789abcdef";
    let hi = D[(b >> 4) as usize] as char;
    let lo = D[(b & 0xf) as usize] as char;
    let mut buf = [0u8; 2];
    buf[0] = hi as u8;
    buf[1] = lo as u8;
    crate::serial::write_str(unsafe { core::str::from_utf8_unchecked(&buf) });
}

/// Served syscalls for the synchronous guest: write, exit, exit_group, brk,
/// set_tid_address, getuid.
pub fn syscall(sp: u64) -> u64 {
    let nr = frame_get(sp, 120);
    let a0 = frame_get(sp, 64);
    let a1 = frame_get(sp, 72);
    let a2 = frame_get(sp, 80);
    unsafe { SYSCALLS += 1 };

    let ret: i64 = match nr {
        64 => write_out(a1 as usize, a2 as usize) as i64,
        93 | 94 => return back_to_kernel(a0 as i64),
        214 => a0 as i64, // brk: one flat window, the break is where they asked
        96 => 0,          // set_tid_address
        174 => 1,         // getuid: the guest is the kernel's guest
        _ => -38,         // ENOSYS
    };
    frame_set(sp, 64, ret as u64);
    // sepc points *at* the ecall; without stepping over it the guest returns to
    // the same instruction and calls write forever
    let sepc = frame_get(sp, 240);
    frame_set(sp, 240, sepc + 4);
    sp
}

/// Anything the synchronous guest does that we did not agree to serve ends its
/// run.
pub fn fault(sp: u64, cause: u64) -> u64 {
    let stval: u64;
    unsafe { core::arch::asm!("csrr {}, stval", out(reg) stval, options(nomem, nostack)) };
    unsafe {
        FAULTS += 1;
        LAST_CAUSE = cause;
        LAST_STVAL = stval;
    }
    crate::serial::write_str("\nguest faulted: scause=");
    crate::serial::write_num(cause as i64);
    crate::serial::write_str(", sepc=");
    crate::serial::write_num(frame_get(sp, 240) as i64);
    crate::serial::write_str(", stval=");
    crate::serial::write_num(stval as i64);
    crate::serial::write_str("\n");
    back_to_kernel(-2)
}

/// Timer tick taken while the synchronous guest ran in U-mode.
pub fn guest_tick() {
    unsafe { GUEST_TICKS += 1 };
}

pub fn guest_ticks() -> u64 {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(GUEST_TICKS)) }
}

// ---- scheduled guest tasks --------------------------------------------
//
// A guest task keeps its state in `sched::Task`: page-table root, exit code,
// syscall/fault counters. Its trap frame lives on its kernel stack (the
// trampoline landed there via sscratch), so a context switch is just handing
// the scheduler a different stack pointer - the same mechanism as S-mode
// tasks, now with SPP=0 and the saved user sp in the frame.

fn current_guest_task() -> Option<usize> {
    let p = crate::sched::sched_ptr();
    unsafe {
        let cur = core::ptr::read_volatile(core::ptr::addr_of!((*p).cur));
        if cur < 0 {
            return None;
        }
        let i = cur as usize;
        if i >= crate::sched::MAX_TASKS {
            return None;
        }
        let guest = core::ptr::read_volatile(core::ptr::addr_of!((*p).tasks[i].is_guest));
        let finished = core::ptr::read_volatile(core::ptr::addr_of!((*p).tasks[i].finished));
        if guest && !finished {
            Some(i)
        } else {
            None
        }
    }
}

fn task_stat_add(i: usize, which: u8, v: u64) {
    let p = crate::sched::sched_ptr();
    unsafe {
        match which {
            0 => {
                let x = core::ptr::read_volatile(core::ptr::addr_of!((*p).tasks[i].wrote));
                core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).tasks[i].wrote), x + v as usize);
            }
            1 => {
                let x = core::ptr::read_volatile(core::ptr::addr_of!((*p).tasks[i].syscalls));
                core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).tasks[i].syscalls), x + v);
            }
            _ => {
                let x = core::ptr::read_volatile(core::ptr::addr_of!((*p).tasks[i].faults));
                core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).tasks[i].faults), x + v);
            }
        }
    }
}

/// Mark a guest task finished, account its promise, and give back its page
/// table and window pages. Caller returns the scheduler's next frame.
fn finish_guest_task(i: usize, code: i64) {
    let p = crate::sched::sched_ptr();
    unsafe {
        let started = core::ptr::read_volatile(core::ptr::addr_of!((*p).tasks[i].started));
        let now = crate::trap::now();
        let took = if started == 0 {
            0
        } else {
            now.saturating_sub(started) / 10_000
        };
        let deadline = core::ptr::read_volatile(core::ptr::addr_of!((*p).tasks[i].budget_ms));
        let missed = took > deadline;
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).tasks[i].exit_code), code);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).tasks[i].took_ms), took);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).tasks[i].missed), missed);
        if missed {
            let m = core::ptr::read_volatile(core::ptr::addr_of!((*p).misses));
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).misses), m + 1);
        }
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).tasks[i].finished), true);
        let nf = core::ptr::read_volatile(core::ptr::addr_of!((*p).n_finished));
        if nf < crate::sched::MAX_TASKS {
            core::ptr::write_volatile(
                core::ptr::addr_of_mut!((*p).finish_order[nf]),
                i as i8,
            );
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).n_finished), nf + 1);
        }
        let root = core::ptr::read_volatile(core::ptr::addr_of!((*p).tasks[i].guest_root));
        if root != 0 {
            // The pages must be freed while the kernel table is active.
            crate::mmu::switch_to_kernel();
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).tasks[i].guest_root), 0);
            release_guest(root);
        }
    }
}

/// Syscall served for a scheduled U-mode task. Counters live in the task, not
/// in a single global guest slot; exit/fault end the task and reschedule.
pub fn task_syscall(sp: u64) -> u64 {
    let i = match current_guest_task() {
        Some(i) => i,
        None => return task_fault(sp, 8),
    };
    let nr = frame_get(sp, 120);
    let a0 = frame_get(sp, 64);
    let a1 = frame_get(sp, 72);
    let a2 = frame_get(sp, 80);
    task_stat_add(i, 1, 1);

    let ret: i64 = match nr {
        64 => {
            let r = write_user(a1 as usize, a2 as usize);
            if r > 0 {
                task_stat_add(i, 0, r as u64);
            }
            r as i64
        }
        93 | 94 => {
            finish_guest_task(i, a0 as i64);
            return crate::sched::sched().switch(sp);
        }
        214 => a0 as i64,
        96 => 0,
        174 => 1,
        _ => -38,
    };
    frame_set(sp, 64, ret as u64);
    let sepc = frame_get(sp, 240);
    frame_set(sp, 240, sepc + 4);
    sp
}

/// A scheduled guest trapped (page fault, illegal instruction...). The task
/// dies with exit code -2, its pages are freed, the kernel keeps running.
pub fn task_fault(sp: u64, cause: u64) -> u64 {
    let stval: u64;
    unsafe { core::arch::asm!("csrr {}, stval", out(reg) stval, options(nomem, nostack)) };
    let i = match current_guest_task() {
        Some(i) => i,
        None => return sp,
    };
    let p = crate::sched::sched_ptr();
    unsafe {
        let f = core::ptr::read_volatile(core::ptr::addr_of!((*p).tasks[i].faults));
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).tasks[i].faults), f + 1);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).tasks[i].last_cause), cause);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*p).tasks[i].last_stval), stval);
    }
    crate::serial::write_str("\nguest faulted: task ");
    crate::serial::write_num(i as i64);
    crate::serial::write_str(", scause=");
    crate::serial::write_num(cause as i64);
    crate::serial::write_str(", sepc=");
    crate::serial::write_num(frame_get(sp, 240) as i64);
    crate::serial::write_str(", stval=");
    crate::serial::write_num(stval as i64);
    crate::serial::write_str("\n");
    finish_guest_task(i, -2);
    crate::sched::sched().switch(sp)
}

pub fn running() -> bool {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(RUNNING)) }
}

pub fn wrote() -> usize {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(WROTE)) }
}

pub fn last_exit() -> i64 {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(EXIT_CODE)) }
}

pub fn syscalls() -> u64 {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(SYSCALLS)) }
}

pub fn faults() -> u64 {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(FAULTS)) }
}

pub fn last_fault_cause() -> u64 {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(LAST_CAUSE)) }
}

pub fn last_fault_stval() -> u64 {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(LAST_STVAL)) }
}

/// Load the ELF, build its own page table, drop to U-mode and return its exit
/// code and bytes written. satp is restored to the kernel space afterwards and
/// the guest's pages are released. The timer runs during the guest too: a 1 ms
/// tick traps from U-mode to S-mode, is counted, and returns to the guest.
pub fn run(k: &Kernel, elf: &[u8]) -> Result<(i64, usize), &'static str> {
    let prep = prepare(elf, USER_STACK_TOP as u64)?;
    unsafe {
        RUNNING = true;
        WROTE = 0;
        SYSCALLS = 0;
        FAULTS = 0;
        LAST_CAUSE = 0;
        LAST_STVAL = 0;
        GUEST_TICKS = 0;
    }
    unsafe {
        USR_ENTRY = prep.entry;
        USR_SP = (USER_STACK_TOP - 16) as u64;
        ENTERING = true;
        // The guest runs under the 1 ms timer: STIE on, SIE off in S-mode so
        // the kernel itself cannot be interrupted before the deliberate trap;
        // the U-mode frame carries SPIE=1, so the timer is live in U-mode.
        crate::trap::disable_timer_irq();
        crate::trap::enable_timer_stie_only();
        crate::trap::arm_timer(crate::sched::TICK);
        // Guest address space: kernel identity map S-only, guest pages U=1.
        mmu::switch_to_guest(prep.root);
        // a deliberate trap: the trampoline saves the kernel context exactly as
        // it would on any other trap, so coming back is symmetric and no
        // register has to be hand-assembled
        core::arch::asm!("unimp", options(nostack));
    }
    // We are back in S-mode, possibly still on the guest page table (the fault
    // path returns here with whatever satp the guest had). Restore the kernel
    // space before touching anything else.
    mmu::switch_to_kernel();
    release_guest(prep.root);
    let _ = k;
    let code = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(EXIT_CODE)) };
    Ok((code, wrote()))
}

#[allow(dead_code)]
pub fn loaded_summary(elf: &[u8]) -> Result<(usize, usize), &'static str> {
    let l = load(elf)?;
    Ok((l.segments, l.bytes))
}
