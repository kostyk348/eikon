// A busy guest: it says hello through write(2), then loops forever in U-mode
// without ever making a syscall. The only way out is the timer taking the CPU
// away from it (preemption) and the scheduler cancelling it at its deadline.
// If the timer never fires in U-mode this guest would hang the machine.

#![no_std]
#![no_main]

use core::arch::asm;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { asm!("li a7, 93", "li a0, 134", "ecall", options(noreturn)) }
}

fn write(fd: usize, buf: &[u8]) -> isize {
    let ret: isize;
    unsafe {
        asm!(
            "ecall",
            in("a7") 64usize,
            in("a0") fd,
            in("a1") buf.as_ptr() as usize,
            in("a2") buf.len(),
            lateout("a0") ret,
            options(nostack)
        )
    };
    ret
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let msg = b"busy guest: spinning in U-mode\n";
    let _ = write(1, msg);
    let mut n: u64 = 0;
    loop {
        n = n.wrapping_add(1);
        unsafe {
            asm!("nop", options(nostack, nomem));
        }
    }
}
