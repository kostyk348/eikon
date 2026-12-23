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
use crate::linux;
use crate::mmu;

pub use crate::mmu::{GUEST_BASE as USER_BASE, GUEST_TOP as USER_STACK_TOP};

const PAGE: usize = mmu::PAGE_SIZE;
const MAX_GUEST_PAGES: usize = 1024;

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
static mut CUR_ROOT: usize = 0;

#[derive(Clone, Copy)]
pub struct LinuxStats {
    pub aux_ok: bool,
    pub aux_entries: usize,
    pub random_ok: bool,
    pub argc: usize,
    pub envc: usize,
    pub sp_aligned: bool,
    pub unknown: u64,
    pub last_unknown: u64,
}

impl LinuxStats {
    pub const fn empty() -> Self {
        LinuxStats {
            aux_ok: false,
            aux_entries: 0,
            random_ok: false,
            argc: 0,
            envc: 0,
            sp_aligned: false,
            unknown: 0,
            last_unknown: 0,
        }
    }
}

static mut LAST_LINUX: LinuxStats = LinuxStats::empty();

pub fn last_linux() -> LinuxStats {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(LAST_LINUX)) }
}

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
    /// First page after the last PT_LOAD (page aligned).
    pub end: usize,
    /// Address where the program headers are readable in guest memory, or 0
    /// if no PT_LOAD covers them (the loader then maps a header page).
    pub phdr_va: usize,
    pub phoff: usize,
    pub phentsize: usize,
    pub phnum: usize,
}

/// A guest address space ready to run. `root` is the pool index; `release`
/// gives back both the page table and the window pages (marked as free).
/// `user_sp` points at the Linux process entry stack (argc, argv, envp, auxv).
pub struct Prepared {
    pub entry: u64,
    pub root: usize,
    pub user_sp: u64,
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
    let mut end = 0usize;
    let mut phdr_va = 0usize;
    let ph_end = phoff + phnum * phentsize;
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
            let seg_end = (vaddr + memsz + PAGE - 1) & !(PAGE - 1);
            if seg_end > end {
                end = seg_end;
            }
            // Program headers (AT_PHDR) must be readable in guest memory. Use
            // the PT_LOAD that covers the file range when there is one; the
            // loader maps a copy of the ELF header page otherwise.
            if phoff >= off && ph_end <= off + filesz {
                phdr_va = vaddr + (phoff - off);
            }
            segments += 1;
            bytes += memsz;
        }
        i += 1;
    }
    if segments == 0 {
        return Err("ENOEXEC: nothing to load");
    }
    Ok(Loaded { entry, segments, bytes, end, phdr_va, phoff, phentsize, phnum })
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

/// Map one 4 KiB page into a live guest's window range at runtime (brk/mmap)
/// and record it in the live registry, refusing a page another guest owns.
pub fn map_window_page(root: usize, va: usize, perms: u64) -> Result<(), &'static str> {
    unsafe {
        let live = &mut *core::ptr::addr_of_mut!(LIVE);
        let mut me: Option<usize> = None;
        let mut s = 0;
        while s < crate::sched::MAX_TASKS {
            if live[s].active {
                if live[s].root == root {
                    me = Some(s);
                } else {
                    let mut i = 0;
                    while i < live[s].n {
                        if live[s].vas[i] == va {
                            return Err("EBUSY: page owned by another guest");
                        }
                        i += 1;
                    }
                }
            }
            s += 1;
        }
        let slot = match me {
            Some(s) => s,
            None => return Err("EINVAL: no such live guest"),
        };
        let mut present = false;
        let mut i = 0;
        while i < live[slot].n {
            if live[slot].vas[i] == va {
                present = true;
            }
            i += 1;
        }
        if !present && live[slot].n >= MAX_GUEST_PAGES {
            return Err("ENOMEM: guest page registry full");
        }
        mmu::map_guest_page(root, va, perms)?;
        if !present {
            let n = live[slot].n;
            live[slot].vas[n] = va;
            live[slot].n = n + 1;
        }
        Ok(())
    }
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

// Linux process-entry stack: argc/argv/envp/auxv below the top of the stack,
// 16-byte aligned, with a real 16-byte AT_RANDOM block. ld.so / musl read this
// before a single instruction of Rust or C runs; a missing AT_RANDOM is an
// immediate crash in startup code, not a graceful fallback.
const STACK_PAGES: usize = 32;
const HEAP_MAX: usize = 512 * 1024;
const MMAP_MAX: usize = 2 * 1024 * 1024;
const HWCAP_RV64GC: u64 = (1 << 0) | (1 << 2) | (1 << 3) | (1 << 5) | (1 << 8) | (1 << 12);

struct StackMeta {
    sp: usize,
    argc: usize,
    envc: usize,
    aux_ok: bool,
    aux_entries: usize,
    random_ok: bool,
}

fn stack_push(cursor: &mut usize, bottom: usize, data: &[u8]) -> Result<usize, &'static str> {
    *cursor -= data.len();
    if *cursor < bottom {
        return Err("ENOMEM: guest stack strings do not fit");
    }
    unsafe {
        core::ptr::copy_nonoverlapping(data.as_ptr(), *cursor as *mut u8, data.len());
    }
    Ok(*cursor)
}

fn build_entry_stack(
    stack_top: usize,
    stack_bottom: usize,
    phdr_va: usize,
    l: &Loaded,
    argv: &[&str],
    envp: &[&str],
) -> Result<StackMeta, &'static str> {
    if argv.len() > 16 || envp.len() > 16 {
        return Err("E2BIG: too many argv/envp strings");
    }
    let random_va = (stack_top - 16) & !15usize;
    let mut rnd = [0u8; 16];
    linux::fill_random(&mut rnd);
    let random_ok =
        rnd.iter().any(|&b| b != 0) && rnd.iter().any(|&b| b != rnd[0]);
    unsafe {
        core::ptr::copy_nonoverlapping(rnd.as_ptr(), random_va as *mut u8, 16);
    }
    let mut cursor = random_va;

    let execfn = argv.first().copied().unwrap_or("guest");
    let mut argv_va = [0usize; 16];
    let mut env_va = [0usize; 16];
    let mut i = 0;
    while i < argv.len() {
        let mut bytes = [0u8; 129];
        let src = argv[i].as_bytes();
        if src.len() + 1 > bytes.len() {
            return Err("E2BIG: argv string too long");
        }
        bytes[..src.len()].copy_from_slice(src);
        argv_va[i] = stack_push(&mut cursor, stack_bottom, &bytes[..src.len() + 1])?;
        i += 1;
    }
    i = 0;
    while i < envp.len() {
        let mut bytes = [0u8; 257];
        let src = envp[i].as_bytes();
        if src.len() + 1 > bytes.len() {
            return Err("E2BIG: env string too long");
        }
        bytes[..src.len()].copy_from_slice(src);
        env_va[i] = stack_push(&mut cursor, stack_bottom, &bytes[..src.len() + 1])?;
        i += 1;
    }
    let mut eb = [0u8; 129];
    let es = execfn.as_bytes();
    if es.len() + 1 > eb.len() {
        return Err("E2BIG: execfn too long");
    }
    eb[..es.len()].copy_from_slice(es);
    let execfn_va = stack_push(&mut cursor, stack_bottom, &eb[..es.len() + 1])?;
    let platform_va = stack_push(&mut cursor, stack_bottom, b"riscv64\0")?;

    let mut aux = [(0u64, 0u64); 20];
    let mut naux = 0usize;
    let mut put = |t: u64, v: u64| {
        aux[naux] = (t, v);
        naux += 1;
    };
    put(3, phdr_va as u64);                     // AT_PHDR
    put(4, l.phentsize as u64);                 // AT_PHENT
    put(5, l.phnum as u64);                     // AT_PHNUM
    put(6, PAGE as u64);                        // AT_PAGESZ
    put(7, 0);                                  // AT_BASE (no interpreter)
    put(8, 0);                                  // AT_FLAGS
    put(9, l.entry);                            // AT_ENTRY
    put(11, linux::UID);                        // AT_UID
    put(12, linux::UID);                        // AT_EUID
    put(13, linux::GID);                        // AT_GID
    put(14, linux::GID);                        // AT_EGID
    put(15, platform_va as u64);                // AT_PLATFORM
    put(16, HWCAP_RV64GC);                      // AT_HWCAP
    put(17, 100);                               // AT_CLKTCK
    put(23, 0);                                 // AT_SECURE
    put(25, random_va as u64);                  // AT_RANDOM
    put(26, 0);                                 // AT_HWCAP2
    put(31, execfn_va as u64);                  // AT_EXECFN
    put(33, 0);                                 // AT_SYSINFO_EHDR (no vDSO yet)
    put(0, 0);                                  // AT_NULL
    let aux_ok = phdr_va != 0
        && l.phentsize == 56
        && l.phnum > 0
        && l.entry != 0
        && random_ok;

    let words = 1 + argv.len() + 1 + envp.len() + 1 + naux * 2;
    let mut sp = cursor - words * 8;
    sp &= !15usize;
    if sp + words * 8 > cursor || sp < stack_bottom {
        return Err("ENOMEM: guest stack arrays do not fit");
    }
    unsafe {
        let mut w = sp as *mut u64;
        let mut store = |v: u64| {
            core::ptr::write_volatile(w, v);
            w = w.add(1);
        };
        store(argv.len() as u64);
        let mut i = 0;
        while i < argv.len() {
            store(argv_va[i] as u64);
            i += 1;
        }
        store(0);
        i = 0;
        while i < envp.len() {
            store(env_va[i] as u64);
            i += 1;
        }
        store(0);
        i = 0;
        while i < naux {
            store(aux[i].0);
            store(aux[i].1);
            i += 1;
        }
    }
    Ok(StackMeta {
        sp,
        argc: argv.len(),
        envc: envp.len(),
        aux_ok,
        aux_entries: naux - 1,
        random_ok,
    })
}

/// Load the ELF into a range of the window, map its pages plus its stack and
/// reserved heap/mmap ranges, and build a fresh Sv39 address space.
pub fn prepare(elf: &[u8], stack_top: u64) -> Result<Prepared, &'static str> {
    prepare_with(elf, stack_top, &["guest"], &[])
}

pub fn prepare_with(
    elf: &[u8],
    stack_top: u64,
    argv: &[&str],
    envp: &[&str],
) -> Result<Prepared, &'static str> {
    let st = stack_top as usize;
    if st < USER_BASE + PAGE * (STACK_PAGES + 1) || st > USER_STACK_TOP || st & (PAGE - 1) != 0 {
        return Err("EINVAL: bad guest stack top");
    }
    let stack_bottom = st - STACK_PAGES * PAGE;
    let mut pages = PageList::new();
    let l = load_into(elf, &mut pages)?;

    // Program headers for AT_PHDR: if no PT_LOAD covers them, map a copy of
    // the ELF header page right after the image.
    let phdr_va;
    let brk_start;
    if l.phdr_va != 0 {
        phdr_va = l.phdr_va;
        brk_start = l.end;
    } else {
        let hdr_va = l.end;
        if hdr_va + PAGE > stack_bottom {
            return Err("ENOMEM: no room for the ELF header page");
        }
        pages.add(hdr_va, mmu::PTE_R)?;
        let n = if elf.len() < PAGE { elf.len() } else { PAGE };
        unsafe {
            let dst = hdr_va as *mut u8;
            core::ptr::copy_nonoverlapping(elf.as_ptr(), dst, n);
            core::ptr::write_bytes(dst.add(n), 0, PAGE - n);
        }
        phdr_va = hdr_va + l.phoff;
        brk_start = hdr_va + PAGE;
    }
    if brk_start + PAGE > stack_bottom {
        return Err("ENOMEM: guest image leaves no room for a stack");
    }

    // Stack pages: mapped RW, zeroed so argv/envp/auxv start from clean memory.
    let mut va = stack_bottom;
    while va < st {
        pages.add(va, mmu::PTE_R | mmu::PTE_W)?;
        unsafe { core::ptr::write_bytes(va as *mut u8, 0, PAGE) };
        va += PAGE;
    }

    // Heap (brk) followed by an anonymous mmap arena. Both are eagerly mapped
    // and zeroed; brk/mmap move cursors inside these ranges.
    let avail = stack_bottom - brk_start;
    if avail < 4 * PAGE {
        return Err("ENOMEM: guest window too small for heap and mmap");
    }
    let mut heap = core::cmp::min(HEAP_MAX, avail / 3);
    heap &= !(PAGE - 1);
    if heap < PAGE {
        heap = PAGE;
    }
    let heap_end = brk_start + heap;
    let mmap_base = heap_end;
    let mut mmap_len = core::cmp::min(MMAP_MAX, stack_bottom - mmap_base);
    mmap_len &= !(PAGE - 1);
    let mmap_end = mmap_base + mmap_len;

    let meta = build_entry_stack(st, stack_bottom, phdr_va, &l, argv, envp)?;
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
    linux::init_proc(
        root,
        brk_start,
        heap_end,
        mmap_base,
        mmap_end,
        meta.argc,
        meta.envc,
        meta.sp & 15 == 0,
        meta.aux_ok,
        meta.aux_entries,
        meta.random_ok,
    );
    Ok(Prepared {
        entry: l.entry,
        root,
        user_sp: meta.sp as u64,
    })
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

/// Served syscalls for the synchronous guest. Exit ends the run; everything
/// else goes through the Linux dispatcher with the guest's own process state.
pub fn syscall(sp: u64) -> u64 {
    let nr = frame_get(sp, 120);
    let a0 = frame_get(sp, 64);
    let a1 = frame_get(sp, 72);
    let a2 = frame_get(sp, 80);
    let a3 = frame_get(sp, 88);
    let a4 = frame_get(sp, 96);
    let a5 = frame_get(sp, 104);
    unsafe { SYSCALLS += 1 };

    if linux::is_exit(nr) {
        return back_to_kernel(a0 as i64);
    }
    let root = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(CUR_ROOT)) };
    let ret = linux::dispatch(root, nr, a0, a1, a2, a3, a4, a5);
    let w = linux::wrote_this();
    if w > 0 {
        unsafe { WROTE += w };
    }
    frame_set(sp, 64, ret as u64);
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
    let a3 = frame_get(sp, 88);
    let a4 = frame_get(sp, 96);
    let a5 = frame_get(sp, 104);
    task_stat_add(i, 1, 1);

    if linux::is_exit(nr) {
        finish_guest_task(i, a0 as i64);
        return crate::sched::sched().switch(sp);
    }
    let p = crate::sched::sched_ptr();
    let root = unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*p).tasks[i].guest_root)) };
    let ret = linux::dispatch(root, nr, a0, a1, a2, a3, a4, a5);
    let w = linux::wrote_this();
    if w > 0 {
        task_stat_add(i, 0, w as u64);
    }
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
    run_with(k, elf, &["guest"], &[])
}

pub fn run_with(
    k: &Kernel,
    elf: &[u8],
    argv: &[&str],
    envp: &[&str],
) -> Result<(i64, usize), &'static str> {
    let prep = prepare_with(elf, USER_STACK_TOP as u64, argv, envp)?;
    unsafe {
        RUNNING = true;
        WROTE = 0;
        SYSCALLS = 0;
        FAULTS = 0;
        LAST_CAUSE = 0;
        LAST_STVAL = 0;
        GUEST_TICKS = 0;
        CUR_ROOT = prep.root;
    }
    unsafe {
        USR_ENTRY = prep.entry;
        USR_SP = prep.user_sp;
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
    let ps = linux::stats(prep.root);
    let snapshot = LinuxStats {
        aux_ok: ps.aux_ok,
        aux_entries: ps.aux_entries,
        random_ok: ps.random_ok,
        argc: ps.argc,
        envc: ps.envc,
        sp_aligned: ps.sp_aligned,
        unknown: ps.unknown,
        last_unknown: ps.last_unknown,
    };
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!(LAST_LINUX), snapshot);
        CUR_ROOT = 0;
    }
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
