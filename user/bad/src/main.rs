// A deliberately hostile guest: it tries to store to the kernel's load address
// (0x8020_0000), which is outside its window. Under Sv39 that store must raise
// a store page fault (scause 15) with stval == 0x8020_0000, and the kernel
// must still be alive afterwards. If the store succeeds, exit 9 tells on us.

#![no_std]
#![no_main]

use core::arch::asm;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { asm!("li a7, 93", "li a0, 134", "ecall", options(noreturn)) }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    unsafe {
        asm!(
            "li t0, 0x80200000",
            "sd zero, 0(t0)",
            "li a7, 93",
            "li a0, 9",
            "ecall",
            options(nostack)
        );
    }
    loop {}
}
