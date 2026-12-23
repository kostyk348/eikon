// T1 guest: a Rust std binary linked statically against musl, packed into the
// eikon guest window at 0x8400_0000. It exercises the Linux ABI eikon must
// serve: the process entry stack (argc/argv/envp/auxv), libc startup, malloc
// (brk + mmap), stdio (write), entropy, and a handful of syscalls exercised
// directly by number so the negative-errno convention is checked too.
//
// Everything it prints is deterministic: the differential harness runs the
// same ELF under qemu-riscv64 and under eikon and compares stdout byte for
// byte and the exit code.

use std::collections::HashMap;
use std::env;

extern "C" {
    fn getauxval(kind: u64) -> u64;
    fn getcwd(buf: *mut u8, size: usize) -> *mut u8;
}

fn auxv(kind: u64) -> u64 {
    unsafe { getauxval(kind) }
}

#[inline(always)]
fn syscall4(nr: u64, a0: u64, a1: u64, a2: u64, a3: u64) -> i64 {
    let ret: i64;
    unsafe {
        core::arch::asm!(
            "ecall",
            in("a7") nr,
            in("a0") a0,
            in("a1") a1,
            in("a2") a2,
            in("a3") a3,
            lateout("a0") ret,
            options(nostack)
        );
    }
    ret
}

fn cstr(buf: &[u8]) -> &str {
    let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    core::str::from_utf8(&buf[..n]).unwrap_or("?")
}

fn main() {
    println!("linux-abi T1: rust std + musl static on eikon");

    let args: Vec<String> = env::args().collect();
    println!("argc={}", args.len());
    println!("argv0={}", args.get(0).map(|s| s.as_str()).unwrap_or("?"));
    println!(
        "env:EIKON_ABI={}",
        env::var("EIKON_ABI").unwrap_or_else(|_| "?".into())
    );

    // auxv: the loader's contract with ld.so / libc startup.
    let pagesz = auxv(6);
    let phdr = auxv(3);
    let phent = auxv(4);
    let phnum = auxv(5);
    let base = auxv(7);
    let flags = auxv(8);
    let entry = auxv(9);
    let uid = auxv(11);
    let euid = auxv(12);
    let gid = auxv(13);
    let egid = auxv(14);
    let hwcap = auxv(16);
    let clktck = auxv(17);
    let random_ptr = auxv(25);
    let _sysinfo = auxv(33);
    let mut rnd = [0u8; 16];
    if random_ptr != 0 {
        unsafe {
            core::ptr::copy_nonoverlapping(random_ptr as *const u8, rnd.as_mut_ptr(), 16);
        }
    }
    let rnd_ok = random_ptr != 0 && rnd.iter().any(|&b| b != 0) && rnd.iter().any(|&b| b != rnd[0]);
    let auxv_ok = pagesz == 4096
        && phdr != 0
        && phent == 56
        && phnum > 0
        && base == 0
        && flags == 0
        && entry != 0
        && uid == 1000
        && euid == 1000
        && gid == 1001
        && egid == 1001
        && hwcap != 0
        && clktck == 100
        && rnd_ok;
    println!(
        "auxv pagesz={} phent={} phnum={} entry_ok={} ids={}/{} hwcap_ok={} clktck={} random_ok={} => {}",
        pagesz,
        phent,
        phnum,
        entry != 0,
        uid,
        gid,
        hwcap != 0,
        clktck,
        rnd_ok,
        if auxv_ok { "ok" } else { "BAD" }
    );

    // getrandom: both directly and through Rust std's HashMap seed.
    let mut gr = [0xAAu8; 16];
    let r = syscall4(278, gr.as_mut_ptr() as u64, 16, 0, 0);
    let gr_ok = r == 16 && gr.iter().any(|&b| b != 0xAA);
    let mut m: HashMap<&str, i64> = HashMap::new();
    m.insert("answer", 42);
    println!(
        "getrandom_ok={} hashmap={}",
        gr_ok,
        m.get("answer").copied().unwrap_or(-1)
    );

    // malloc / brk / mmap through Vec.
    let v: Vec<u64> = (0..1000).collect();
    println!("vec_sum={}", v.iter().sum::<u64>());

    // uname(160).
    let mut uts = [0u8; 6 * 65];
    let ur = syscall4(160, uts.as_mut_ptr() as u64, 0, 0, 0);
    let field = |i: usize| -> String { cstr(&uts[i * 65..(i + 1) * 65]).to_string() };
    println!(
        "uname ret={} sysname={} release={} machine={}",
        ur,
        field(0),
        field(2),
        field(4)
    );

    // ids: deterministic 1000; pid/tid only checked as plausible.
    let getuid = syscall4(174, 0, 0, 0, 0);
    let geteuid = syscall4(175, 0, 0, 0, 0);
    let getgid = syscall4(176, 0, 0, 0, 0);
    let getegid = syscall4(177, 0, 0, 0, 0);
    let getpid = syscall4(172, 0, 0, 0, 0);
    let gettid = syscall4(178, 0, 0, 0, 0);
    println!(
        "ids uid={} euid={} gid={} egid={} pid_ok={} tid_ok={}",
        getuid,
        geteuid,
        getgid,
        getegid,
        getpid > 0,
        gettid > 0
    );

    // clock_gettime(113): only its shape is deterministic.
    let mut ts = [0i64; 2];
    let cr = syscall4(113, 1, ts.as_mut_ptr() as u64, 0, 0);
    println!(
        "clock_gettime_ok={}",
        cr == 0 && ts[0] >= 0 && ts[1] >= 0 && ts[1] < 1_000_000_000
    );

    // getcwd(through libc) and a raw readlinkat on /proc/self/exe.
    let mut cwd = [0u8; 128];
    let cw = unsafe { getcwd(cwd.as_mut_ptr(), cwd.len()) };
    println!(
        "getcwd_ok={} cwd={}",
        !cw.is_null(),
        cstr(&cwd)
    );
    let exe_path = b"/proc/self/exe\0";
    let mut lb = [0u8; 128];
    let lr = syscall4(
        78,
        (-100i64) as u64,
        exe_path.as_ptr() as u64,
        lb.as_mut_ptr() as u64,
        lb.len() as u64,
    );
    println!("readlinkat_ok={}", lr > 0);

    // ioctl on a non-tty must be ENOTTY, errno returned as -25 in a0.
    let mut tio = [0u8; 64];
    let ir = syscall4(29, 1, 0x5401, tio.as_mut_ptr() as u64, 0);
    println!("ioctl_tcgets={}", ir);

    // openat / write / close on /dev/null, and ENOENT as -2.
    let noent = b"/no/such/eikon/path\0";
    let nr = syscall4(56, (-100i64) as u64, noent.as_ptr() as u64, 0, 0);
    println!("openat_missing={}", nr);
    let devnull = b"/dev/null\0";
    let fd = syscall4(56, (-100i64) as u64, devnull.as_ptr() as u64, 1, 0);
    let mut ok = false;
    if fd >= 3 {
        let wr = syscall4(64, fd as u64, b"x".as_ptr() as u64, 1, 0);
        let cl = syscall4(57, fd as u64, 0, 0, 0);
        ok = wr == 1 && cl == 0;
    }
    println!("devnull_ok={}", ok);

    // fstat(1), faccessat("/"), prlimit64, sched_getaffinity.
    let mut st = [0u8; 160];
    let fr = syscall4(80, 1, st.as_mut_ptr() as u64, 0, 0);
    println!("fstat_stdout_ok={}", fr == 0);
    let root = b"/\0";
    let ar = syscall4(48, (-100i64) as u64, root.as_ptr() as u64, 0, 0);
    println!("faccessat_root_ok={}", ar == 0);
    let mut rl = [0u8; 16];
    let pr = syscall4(261, 0, 7, 0, rl.as_mut_ptr() as u64);
    println!("prlimit64_ok={}", pr == 0);
    let mut mask = [0u8; 8];
    let sa = syscall4(123, 0, 8, mask.as_mut_ptr() as u64, 0);
    println!("sched_getaffinity_ok={}", sa > 0 && mask[0] != 0);

    // Unknown syscall / rseq must come back as -ENOSYS, not 0.
    let unk = syscall4(999, 0, 0, 0, 0);
    println!("unknown_syscall={}", unk);
    let rseq = syscall4(293, 0, 0, 0, 0);
    println!("rseq={}", if rseq == -38 { -38 } else { rseq });

    println!("exiting=42");
    std::process::exit(42);
}
