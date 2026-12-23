// eikon: the Linux syscall ABI surface (riscv64, asm-generic numbers).
//
// Every syscall returns a value in a0; Linux conventions apply: a negative
// value is -errno (ENOENT=2, ENOTTY=25, ENOSYS=38, ...), a non-negative value
// is the result. musl and Rust's std both rely on exactly that, not on a
// separate errno slot.
//
// State lives per guest address space (indexed by its page-table root), so a
// guest's brk/mmap cursors and counters do not leak into another guest's.
// Page backing is the pre-mapped heap/mmap ranges the loader reserved inside
// the guest window; brk and mmap move within them, they do not map new frames.

use crate::mmu;

pub const NROOT: usize = mmu::POOL_PAGES;

pub const ENOENT: i64 = 2;
pub const EBADF: i64 = 9;
pub const EAGAIN: i64 = 11;
pub const ENOMEM: i64 = 12;
pub const EFAULT: i64 = 14;
pub const EINVAL: i64 = 22;
pub const ENOTTY: i64 = 25;
pub const ESPIPE: i64 = 29;
pub const ERANGE: i64 = 34;
pub const ENOSYS: i64 = 38;

pub const UID: u64 = 1000;
pub const GID: u64 = 1001;

// asm-generic/riscv64 syscall numbers used below.
const NR_IOCTL: u64 = 29;
const NR_FCNTL: u64 = 25;
const NR_GETCWD: u64 = 17;
const NR_FACCESSAT: u64 = 48;
const NR_OPENAT: u64 = 56;
const NR_CLOSE: u64 = 57;
const NR_LSEEK: u64 = 62;
const NR_READ: u64 = 63;
const NR_WRITE: u64 = 64;
const NR_READV: u64 = 65;
const NR_WRITEV: u64 = 66;
const NR_PPOLL: u64 = 73;
const NR_READLINKAT: u64 = 78;
const NR_NEWFSTATAT: u64 = 79;
const NR_FSTAT: u64 = 80;
const NR_EXIT: u64 = 93;
const NR_EXIT_GROUP: u64 = 94;
const NR_SET_TID_ADDRESS: u64 = 96;
const NR_FUTEX: u64 = 98;
const NR_SET_ROBUST_LIST: u64 = 99;
const NR_NANOSLEEP: u64 = 101;
const NR_CLOCK_GETTIME: u64 = 113;
const NR_CLOCK_GETRES: u64 = 114;
const NR_CLOCK_NANOSLEEP: u64 = 115;
const NR_SCHED_GETAFFINITY: u64 = 123;
const NR_SCHED_YIELD: u64 = 124;
const NR_KILL: u64 = 129;
const NR_TKILL: u64 = 130;
const NR_TGKILL: u64 = 131;
const NR_SIGALTSTACK: u64 = 132;
const NR_RT_SIGACTION: u64 = 134;
const NR_RT_SIGPROCMASK: u64 = 135;
const NR_RT_SIGRETURN: u64 = 139;
const NR_TIMES: u64 = 153;
const NR_UNAME: u64 = 160;
const NR_GETRUSAGE: u64 = 165;
const NR_GETTIMEOFDAY: u64 = 169;
const NR_GETPID: u64 = 172;
const NR_GETPPID: u64 = 173;
const NR_GETUID: u64 = 174;
const NR_GETEUID: u64 = 175;
const NR_GETGID: u64 = 176;
const NR_GETEGID: u64 = 177;
const NR_GETTID: u64 = 178;
const NR_SYSINFO: u64 = 179;
const NR_BRK: u64 = 214;
const NR_MUNMAP: u64 = 215;
const NR_MREMAP: u64 = 216;
const NR_MMAP: u64 = 222;
const NR_MPROTECT: u64 = 226;
const NR_MADVISE: u64 = 233;
const NR_RISCV_HWPROBE: u64 = 258;
const NR_PRLIMIT64: u64 = 261;
const NR_GETRANDOM: u64 = 278;
const NR_MEMBARRIER: u64 = 283;
const NR_RSEQ: u64 = 293;
const NR_CLONE: u64 = 220;
const NR_CLONE3: u64 = 435;
const NR_EXECVE: u64 = 221;
const NR_WAIT4: u64 = 260;

#[derive(Clone, Copy)]
pub struct Proc {
    pub brk_start: usize,
    pub brk_cur: usize,
    pub heap_mapped: usize,
    pub heap_end: usize,
    pub mmap_base: usize,
    pub mmap_cur: usize,
    pub mmap_end: usize,
    pub tid: i64,
    pub tid_addr: usize,
    pub robust: usize,
    pub argc: usize,
    pub envc: usize,
    pub sp_aligned: bool,
    pub aux_ok: bool,
    pub aux_entries: usize,
    pub random_ok: bool,
    pub unknown: u64,
    pub last_unknown: u64,
}

impl Proc {
    const fn empty() -> Self {
        Proc {
            brk_start: 0,
            brk_cur: 0,
            heap_mapped: 0,
            heap_end: 0,
            mmap_base: 0,
            mmap_cur: 0,
            mmap_end: 0,
            tid: 1,
            tid_addr: 0,
            robust: 0,
            argc: 0,
            envc: 0,
            sp_aligned: false,
            aux_ok: false,
            aux_entries: 0,
            random_ok: false,
            unknown: 0,
            last_unknown: 0,
        }
    }
}

static mut PROCS: [Proc; NROOT] = [const { Proc::empty() }; NROOT];

fn proc_mut(root: usize) -> &'static mut Proc {
    unsafe {
        let base = core::ptr::addr_of_mut!(PROCS) as *mut Proc;
        if root >= NROOT {
            return &mut *base;
        }
        &mut *base.add(root)
    }
}

pub fn init_proc(
    root: usize,
    brk_start: usize,
    heap_end: usize,
    mmap_base: usize,
    mmap_end: usize,
    argc: usize,
    envc: usize,
    sp_aligned: bool,
    aux_ok: bool,
    aux_entries: usize,
    random_ok: bool,
) {
    let mut p = Proc::empty();
    p.brk_start = brk_start;
    p.brk_cur = brk_start;
    p.heap_mapped = brk_start;
    p.heap_end = heap_end;
    p.mmap_base = mmap_base;
    p.mmap_cur = mmap_base;
    p.mmap_end = mmap_end;
    p.argc = argc;
    p.envc = envc;
    p.sp_aligned = sp_aligned;
    p.aux_ok = aux_ok;
    p.aux_entries = aux_entries;
    p.random_ok = random_ok;
    if root < NROOT {
        unsafe {
            let base = core::ptr::addr_of_mut!(PROCS) as *mut Proc;
            *base.add(root) = p;
        }
    }
}

pub fn stats(root: usize) -> Proc {
    if root < NROOT {
        unsafe {
            let base = core::ptr::addr_of!(PROCS) as *const Proc;
            *base.add(root)
        }
    } else {
        Proc::empty()
    }
}

// ---- entropy ----------------------------------------------------------
// No hardware RNG on the virt machine; mix the cycle/time counter and object
// addresses into a splitmix stream. Enough to seed AT_RANDOM / getrandom for
// libc's pointer guard and hash seeds.

static mut RNG: u64 = 0;
static mut RNG_COUNT: u64 = 0;

fn next_rand() -> u64 {
    unsafe {
        let mut s = core::ptr::read_volatile(core::ptr::addr_of!(RNG));
        let c = core::ptr::read_volatile(core::ptr::addr_of!(RNG_COUNT));
        if s == 0 {
            let t = crate::trap::now();
            let a = core::ptr::addr_of!(RNG) as u64;
            s = crate::image::mix(t ^ a.rotate_left(13), c.wrapping_add(0x9e37_79b9_7f4a_7c15), a);
            if s == 0 {
                s = 0x5eed_1234_abcd_9876;
            }
        }
        s ^= s >> 30;
        s = s.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        s ^= s >> 27;
        s = s.wrapping_mul(0x94d0_49bb_1331_11eb);
        s ^= s >> 31;
        core::ptr::write_volatile(core::ptr::addr_of_mut!(RNG), s);
        core::ptr::write_volatile(core::ptr::addr_of_mut!(RNG_COUNT), c.wrapping_add(1));
        s
    }
}

pub fn fill_random(buf: &mut [u8]) {
    let mut i = 0;
    while i < buf.len() {
        let v = next_rand();
        let b = v.to_le_bytes();
        let mut j = 0;
        while j < 8 && i < buf.len() {
            buf[i] = b[j];
            i += 1;
            j += 1;
        }
    }
}

// ---- guest memory helpers --------------------------------------------

/// Copy `data` into a guest buffer after checking every page is user-writable.
fn copy_to_user(va: usize, data: &[u8]) -> i64 {
    if data.is_empty() {
        return 0;
    }
    if !mmu::user_range_writable(va, data.len()) {
        return -EFAULT;
    }
    unsafe {
        core::ptr::copy_nonoverlapping(data.as_ptr(), va as *mut u8, data.len());
    }
    0
}

fn read_user_u8(va: usize) -> Option<u8> {
    if !mmu::user_range_ok(va, 1) {
        return None;
    }
    Some(unsafe { core::ptr::read_volatile(va as *const u8) })
}

fn copy_cstr(va: usize, out: &mut [u8]) -> Option<usize> {
    let mut i = 0;
    while i < out.len() {
        let b = read_user_u8(va.checked_add(i)?)?;
        out[i] = b;
        if b == 0 {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn path_is(va: usize, want: &[u8]) -> bool {
    let mut buf = [0u8; 256];
    match copy_cstr(va, &mut buf) {
        Some(n) => n == want.len() && &buf[..n] == want,
        None => false,
    }
}

static mut WROTE_THIS: usize = 0;

pub fn wrote_this() -> usize {
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(WROTE_THIS)) }
}

fn emit(buf_va: usize, len: usize, fd: u64) -> i64 {
    if len == 0 {
        return 0;
    }
    if len > (1 << 20) || buf_va == 0 || !mmu::user_range_ok(buf_va, len) {
        return -EFAULT;
    }
    let bytes = unsafe { core::slice::from_raw_parts(buf_va as *const u8, len) };
    if fd == 1 || fd == 2 {
        match core::str::from_utf8(bytes) {
            Ok(s) => crate::serial::write_str(s),
            Err(_) => {
                for b in bytes {
                    crate::serial::write_str("\\x");
                    let d = b"0123456789abcdef";
                    let hx = [d[(b >> 4) as usize], d[(b & 0xf) as usize]];
                    crate::serial::write_str(unsafe { core::str::from_utf8_unchecked(&hx) });
                }
            }
        }
        unsafe { WROTE_THIS += len };
        len as i64
    } else if fd >= 3 {
        // /dev/null and friends accept and discard writes.
        unsafe { WROTE_THIS += len };
        len as i64
    } else {
        -EBADF
    }
}

fn do_read(fd: u64, buf_va: usize, len: usize) -> i64 {
    if len == 0 {
        return 0;
    }
    if buf_va == 0 || !mmu::user_range_writable(buf_va, len) {
        return -EFAULT;
    }
    if fd == 4 {
        unsafe { core::ptr::write_bytes(buf_va as *mut u8, 0, len) };
        return len as i64;
    }
    if fd == 5 {
        let b = unsafe { core::slice::from_raw_parts_mut(buf_va as *mut u8, len) };
        fill_random(b);
        return len as i64;
    }
    if fd == 0 || fd == 3 {
        return 0; // EOF on the serial console in this milestone
    }
    -EBADF
}

fn fill_stat(va: usize, mode: u32, size: i64) -> i64 {
    let mut st = [0u8; 128];
    st[16..20].copy_from_slice(&mode.to_le_bytes());
    st[20..24].copy_from_slice(&1u32.to_le_bytes()); // nlink
    st[24..28].copy_from_slice(&(UID as u32).to_le_bytes());
    st[28..32].copy_from_slice(&(GID as u32).to_le_bytes());
    st[48..56].copy_from_slice(&size.to_le_bytes());
    st[56..60].copy_from_slice(&4096u32.to_le_bytes());
    let r = copy_to_user(va, &st);
    if r < 0 {
        r
    } else {
        0
    }
}

fn map_zero_pages(root: usize, from: usize, to: usize) -> Result<(), ()> {
    let mut va = from & !4095usize;
    while va < to {
        if crate::user::map_window_page(root, va, mmu::PTE_R | mmu::PTE_W).is_err() {
            return Err(());
        }
        unsafe { core::ptr::write_bytes(va as *mut u8, 0, 4096) };
        va += 4096;
    }
    Ok(())
}

fn do_mmap(
    root: usize,
    p: &mut Proc,
    addr: u64,
    len: u64,
    _prot: u64,
    flags: u64,
    fd: i64,
    _off: u64,
) -> i64 {
    let fixed = flags & 0x10 != 0;
    let anon = flags & 0x20 != 0;
    if len == 0 {
        return -EINVAL;
    }
    let len = (len as usize + 4095) & !4095usize;
    if !anon && fd >= 0 {
        return -ENOSYS; // file-backed mmap arrives with the dynamic loader (M4)
    }
    if fixed {
        let a = addr as usize;
        if a < mmu::GUEST_BASE || a + len > mmu::GUEST_TOP || a & 4095 != 0 {
            return -EINVAL;
        }
        if (a >= p.mmap_base && a + len <= p.mmap_end)
            || (a >= p.brk_start && a + len <= p.heap_end)
        {
            // MAP_FIXED inside a reserved range: make sure the pages exist;
            // do not clear them (the caller may be re-protecting its own data).
            if map_zero_pages(root, a, a + len).is_err() {
                return -ENOMEM;
            }
            return a as i64;
        }
        return -ENOMEM;
    }
    if p.mmap_cur + len > p.mmap_end {
        return -ENOMEM;
    }
    let a = p.mmap_cur;
    if map_zero_pages(root, a, a + len).is_err() {
        return -ENOMEM;
    }
    p.mmap_cur += len;
    a as i64
}

fn do_futex(root: usize, a0: u64, a1: u64, a2: u64) -> i64 {
    let _ = root;
    let op = a1 & 0x7f;
    if op == 0 {
        // FUTEX_WAIT: single-threaded guest. If the value no longer matches,
        // -EAGAIN is the honest answer; if it matches there is nobody to wake
        // us, so returning 0 (a spurious wakeup) is legal and cannot wedge.
        if a0 == 0 || !mmu::user_range_ok(a0 as usize, 4) {
            return -EFAULT;
        }
        let v = unsafe { core::ptr::read_volatile(a0 as *const u32) } as u64;
        if v != a2 {
            return -EAGAIN;
        }
        return 0;
    }
    if op == 1 {
        return 0; // FUTEX_WAKE, nothing is sleeping
    }
    -ENOSYS
}

fn do_getrandom(buf_va: u64, len: u64) -> i64 {
    if len == 0 {
        return 0;
    }
    if len > (1 << 20) || buf_va == 0 || !mmu::user_range_writable(buf_va as usize, len as usize) {
        return -EFAULT;
    }
    let b = unsafe { core::slice::from_raw_parts_mut(buf_va as *mut u8, len as usize) };
    fill_random(b);
    len as i64
}

/// Dispatch one syscall. `root` selects the per-guest process state.
/// Returns the value to place in a0; negative values are -errno.
pub fn dispatch(root: usize, nr: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!(WROTE_THIS), 0);
    }
    let p = proc_mut(root);
    match nr {
        NR_WRITE => emit(a1 as usize, a2 as usize, a0),
        NR_WRITEV => {
            if a1 == 0 || a2 > 64 || !mmu::user_range_ok(a1 as usize, (a2 as usize) * 16) {
                return -EFAULT;
            }
            let mut total: i64 = 0;
            let mut i = 0u64;
            while i < a2 {
                let base = a1 as usize + (i as usize) * 16;
                let b = unsafe { core::ptr::read_volatile(base as *const u64) };
                let l = unsafe { core::ptr::read_volatile((base + 8) as *const u64) };
                let r = emit(b as usize, l as usize, a0);
                if r < 0 {
                    return if total > 0 { total } else { r };
                }
                total += r;
                i += 1;
            }
            total
        }
        NR_READ => do_read(a0, a1 as usize, a2 as usize),
        NR_READV => {
            if a1 == 0 || a2 > 64 || !mmu::user_range_ok(a1 as usize, (a2 as usize) * 16) {
                return -EFAULT;
            }
            let mut total: i64 = 0;
            let mut i = 0u64;
            while i < a2 {
                let base = a1 as usize + (i as usize) * 16;
                let b = unsafe { core::ptr::read_volatile(base as *const u64) };
                let l = unsafe { core::ptr::read_volatile((base + 8) as *const u64) };
                let r = do_read(a0, b as usize, l as usize);
                if r < 0 {
                    return if total > 0 { total } else { r };
                }
                total += r;
                i += 1;
            }
            total
        }
        NR_OPENAT => {
            let mut buf = [0u8; 256];
            match copy_cstr(a1 as usize, &mut buf) {
                None => -EFAULT,
                Some(n) => {
                    let path = &buf[..n];
                    if path == b"/dev/null" {
                        3
                    } else if path == b"/dev/zero" {
                        4
                    } else if path == b"/dev/urandom" || path == b"/dev/random" {
                        5
                    } else if path == b"/proc/self/exe" {
                        6
                    } else {
                        -ENOENT
                    }
                }
            }
        }
        NR_CLOSE => {
            if a0 <= 6 {
                0
            } else {
                -EBADF
            }
        }
        NR_LSEEK => {
            if a0 <= 2 {
                -ESPIPE
            } else if a0 <= 6 {
                0
            } else {
                -EBADF
            }
        }
        NR_FSTAT => {
            if a0 <= 2 || (3..=5).contains(&a0) {
                fill_stat(a1 as usize, 0o020666, 0)
            } else {
                -EBADF
            }
        }
        NR_NEWFSTATAT => {
            if path_is(a1 as usize, b"/") {
                fill_stat(a2 as usize, 0o040755, 0)
            } else if path_is(a1 as usize, b"/dev/null") || path_is(a1 as usize, b"/dev/zero") {
                fill_stat(a2 as usize, 0o020666, 0)
            } else if path_is(a1 as usize, b"/proc/self/exe") {
                fill_stat(a2 as usize, 0o100555, 0)
            } else {
                -ENOENT
            }
        }
        NR_IOCTL => {
            if a0 <= 6 {
                -ENOTTY
            } else {
                -EBADF
            }
        }
        NR_FCNTL => {
            if a0 <= 6 {
                0
            } else {
                -EBADF
            }
        }
        NR_FACCESSAT => {
            if path_is(a1 as usize, b"/")
                || path_is(a1 as usize, b"/dev/null")
                || path_is(a1 as usize, b"/proc/self/exe")
            {
                0
            } else {
                -ENOENT
            }
        }
        NR_GETCWD => {
            if a1 < 2 {
                return -ERANGE;
            }
            let r = copy_to_user(a0 as usize, b"/\0");
            if r < 0 {
                r
            } else {
                2
            }
        }
        NR_READLINKAT => {
            if path_is(a1 as usize, b"/proc/self/exe") {
                let dst = b"/linux-hello";
                let n = core::cmp::min(dst.len(), a3 as usize);
                let r = copy_to_user(a2 as usize, &dst[..n]);
                if r < 0 { r } else { n as i64 }
            } else if path_is(a1 as usize, b"/proc/self/cwd") {
                let dst = b"/";
                let n = core::cmp::min(dst.len(), a3 as usize);
                let r = copy_to_user(a2 as usize, &dst[..n]);
                if r < 0 { r } else { n as i64 }
            } else {
                -ENOENT
            }
        }
        NR_UNAME => {
            let mut uts = [0u8; 6 * 65];
            let put = |uts: &mut [u8; 390], i: usize, s: &[u8]| {
                let off = i * 65;
                let n = core::cmp::min(s.len(), 64);
                uts[off..off + n].copy_from_slice(&s[..n]);
            };
            put(&mut uts, 0, b"Linux");
            put(&mut uts, 1, b"eikon");
            put(&mut uts, 2, b"6.1.0-eikon");
            put(&mut uts, 3, b"#1 eikon");
            put(&mut uts, 4, b"riscv64");
            put(&mut uts, 5, b"(none)");
            let r = copy_to_user(a0 as usize, &uts);
            if r < 0 { r } else { 0 }
        }
        NR_GETUID | NR_GETEUID => UID as i64,
        NR_GETGID | NR_GETEGID => GID as i64,
        NR_GETPID | NR_GETTID => p.tid,
        NR_GETPPID => 0,
        NR_SET_TID_ADDRESS => {
            p.tid_addr = a0 as usize;
            p.tid
        }
        NR_SET_ROBUST_LIST => {
            p.robust = a0 as usize;
            0
        }
        NR_GETRANDOM => do_getrandom(a0, a1),
        NR_CLOCK_GETTIME => {
            // timebase is 10 MHz: one second is 10_000_000 ticks.
            let t = crate::trap::now();
            let sec = (t / 10_000_000) as i64;
            let nsec = ((t % 10_000_000) * 100) as i64;
            let r = copy_to_user(a1 as usize, &sec.to_le_bytes());
            if r < 0 {
                return r;
            }
            let r = copy_to_user(a1 as usize + 8, &nsec.to_le_bytes());
            if r < 0 { r } else { 0 }
        }
        NR_CLOCK_GETRES => {
            let r = copy_to_user(a1 as usize, &0i64.to_le_bytes());
            if r < 0 {
                return r;
            }
            let r = copy_to_user(a1 as usize + 8, &100i64.to_le_bytes());
            if r < 0 { r } else { 0 }
        }
        NR_GETTIMEOFDAY => {
            let t = crate::trap::now();
            let sec = (t / 10_000_000) as i64;
            let usec = ((t % 10_000_000) / 10) as i64;
            let r = copy_to_user(a0 as usize, &sec.to_le_bytes());
            if r < 0 {
                return r;
            }
            let r = copy_to_user(a0 as usize + 8, &usec.to_le_bytes());
            if r < 0 { r } else { 0 }
        }
        NR_NANOSLEEP | NR_CLOCK_NANOSLEEP => 0,
        NR_RT_SIGACTION => {
            if a2 != 0 {
                let z = [0u8; 32];
                let r = copy_to_user(a2 as usize, &z);
                if r < 0 {
                    return r;
                }
            }
            0
        }
        NR_RT_SIGPROCMASK => {
            if a2 != 0 {
                let z = [0u8; 8];
                let r = copy_to_user(a2 as usize, &z);
                if r < 0 {
                    return r;
                }
            }
            0
        }
        NR_SIGALTSTACK => {
            if a1 != 0 {
                let z = [0u8; 24];
                let r = copy_to_user(a1 as usize, &z);
                if r < 0 {
                    return r;
                }
            }
            0
        }
        NR_PPOLL => 0,
        NR_SCHED_GETAFFINITY => {
            if a1 < 8 {
                return -EINVAL;
            }
            let mask = 1u64;
            let r = copy_to_user(a2 as usize, &mask.to_le_bytes());
            if r < 0 { r } else { 8 }
        }
        NR_SCHED_YIELD => 0,
        NR_PRLIMIT64 => {
            if a3 != 0 {
                let (cur, max): (u64, u64) = match a1 {
                    3 => (8 * 1024 * 1024, u64::MAX), // RLIMIT_STACK
                    7 => (1024, 1024),                // RLIMIT_NOFILE
                    _ => (1024 * 1024, u64::MAX),
                };
                let mut buf = [0u8; 16];
                buf[0..8].copy_from_slice(&cur.to_le_bytes());
                buf[8..16].copy_from_slice(&max.to_le_bytes());
                let r = copy_to_user(a3 as usize, &buf);
                if r < 0 {
                    return r;
                }
            }
            0
        }
        NR_BRK => {
            if a0 == 0 {
                return p.brk_cur as i64;
            }
            let want = a0 as usize;
            if want < p.brk_start || want > p.heap_end {
                return p.brk_cur as i64;
            }
            let target_page = (want + 4095) & !4095usize;
            if target_page > p.heap_mapped {
                if map_zero_pages(root, p.heap_mapped, target_page).is_err() {
                    return p.brk_cur as i64;
                }
                p.heap_mapped = target_page;
            }
            p.brk_cur = want;
            p.brk_cur as i64
        }
        NR_MMAP => do_mmap(root, p, a0, a1, a2, a3, a4 as i64, a5),
        NR_MUNMAP => 0,
        NR_MPROTECT => 0,
        NR_MADVISE => 0,
        NR_MREMAP => -ENOSYS,
        NR_TIMES => 100,
        NR_GETRUSAGE => {
            if a1 != 0 {
                let z = [0u8; 144];
                let r = copy_to_user(a1 as usize, &z);
                if r < 0 {
                    return r;
                }
            }
            0
        }
        NR_SYSINFO => {
            if a0 != 0 {
                let z = [0u8; 112];
                let r = copy_to_user(a0 as usize, &z);
                if r < 0 {
                    return r;
                }
            }
            0
        }
        NR_FUTEX => do_futex(root, a0, a1, a2),
        NR_RSEQ | NR_RISCV_HWPROBE | NR_MEMBARRIER => -ENOSYS,
        NR_KILL | NR_TKILL | NR_TGKILL | NR_RT_SIGRETURN => -ENOSYS,
        NR_CLONE | NR_CLONE3 | NR_EXECVE | NR_WAIT4 => -ENOSYS,
        NR_EXIT | NR_EXIT_GROUP => 0, // handled by the caller
        _ => {
            p.unknown += 1;
            p.last_unknown = nr;
            -ENOSYS
        }
    }
}

pub fn is_exit(nr: u64) -> bool {
    nr == NR_EXIT || nr == NR_EXIT_GROUP
}

