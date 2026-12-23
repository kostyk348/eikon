// eikon: Sv39 paging and the two address spaces (kernel and guest).
//
// Only compiled for the bare-metal target: the host build is a Linux program
// and has no MMU to program. That is stated in README and host/, not papered
// over with a pretend stub.
//
// Layout:
//   * kernel space: identity map of RAM (0x8000_0000..0x8800_0000, 2 MiB
//     leaves) and the UART/virtio MMIO window (0x1000_0000, 2 MiB). All
//     leaves are supervisor-only (U=0): U-mode never sees the kernel.
//   * guest space: the same supervisor identity map, except the 16 MiB guest
//     window (0x8400_0000..0x8500_0000) is not identity-mapped; instead only
//     the pages the loader mapped for the ELF segments and the guest stack
//     exist there, with U=1 and per-page R/W/X permissions.
//   * page tables come from a fixed static pool (no allocator).
//
// DMA: virtio descriptors must carry physical addresses. The kernel direct
// map is the identity, so virt_to_phys()/phys_to_virt() are the identity
// today - but every descriptor and every guest-window write goes through
// them, so the day the map stops being 1:1 there is one place to fix.

use core::arch::asm;

pub const PAGE_SIZE: usize = 4096;
pub const RAM_BASE: usize = 0x8000_0000;
pub const RAM_SIZE: usize = 128 * 1024 * 1024;
pub const MMIO_BASE: usize = 0x1000_0000;

pub const GUEST_BASE: usize = 0x8400_0000;
pub const GUEST_TOP: usize = 0x8500_0000;

pub const PTE_V: u64 = 1 << 0;
pub const PTE_R: u64 = 1 << 1;
pub const PTE_W: u64 = 1 << 2;
pub const PTE_X: u64 = 1 << 3;
pub const PTE_U: u64 = 1 << 4;
pub const PTE_A: u64 = 1 << 6;
pub const PTE_D: u64 = 1 << 7;

const KERNEL_LEAF: u64 = PTE_V | PTE_R | PTE_W | PTE_X | PTE_A | PTE_D;

const POOL_PAGES: usize = 16;
const KERNEL_PAGES: usize = 3; // root + L1 for RAM + L1 for MMIO

#[repr(C, align(4096))]
#[derive(Clone, Copy)]
struct Table([u64; 512]);

impl core::ops::Index<usize> for Table {
    type Output = u64;
    fn index(&self, i: usize) -> &u64 {
        &self.0[i]
    }
}

impl core::ops::IndexMut<usize> for Table {
    fn index_mut(&mut self, i: usize) -> &mut u64 {
        &mut self.0[i]
    }
}

static mut POOL: [Table; POOL_PAGES] = [Table([0; 512]); POOL_PAGES];
static mut POOL_USED: usize = 0;
static mut KERNEL_ROOT: usize = 0;

pub fn virt_to_phys(va: usize) -> usize {
    va
}

pub fn phys_to_virt(pa: usize) -> usize {
    pa
}

unsafe fn table_at(idx: usize) -> *mut Table {
    (core::ptr::addr_of_mut!(POOL) as *mut Table).add(idx)
}

unsafe fn alloc_table() -> Option<usize> {
    if POOL_USED >= POOL_PAGES {
        return None;
    }
    let idx = POOL_USED;
    POOL_USED += 1;
    let t = table_at(idx);
    core::ptr::write_bytes(t as *mut u8, 0, PAGE_SIZE);
    Some(idx)
}

fn pte_ppn(pa: usize) -> u64 {
    ((pa as u64 >> 12) & ((1u64 << 44) - 1)) << 10
}

fn leaf(pa: usize, flags: u64) -> u64 {
    pte_ppn(pa) | flags | PTE_V | PTE_A | PTE_D
}

fn nonleaf(table_idx: usize) -> u64 {
    pte_ppn(unsafe { table_at(table_idx) as usize }) | PTE_V
}

/// Kernel address space: identity map everything the kernel touches.
pub fn init() {
    unsafe {
        let root = alloc_table().expect("mmu pool: root");
        let l1_ram = alloc_table().expect("mmu pool: ram");
        let l1_mmio = alloc_table().expect("mmu pool: mmio");
        debug_assert_eq!(root, 0);
        debug_assert_eq!(l1_ram, 1);
        debug_assert_eq!(l1_mmio, 2);

        // Sv39 root index = VA[38:30]. RAM is at 0x8000_0000 -> 2; MMIO is at
        // 0x1000_0000 -> 0.
        (*table_at(root)).0[2] = nonleaf(l1_ram);
        (*table_at(root)).0[0] = nonleaf(l1_mmio);

        let pages = RAM_SIZE / (2 * 1024 * 1024);
        let mut i = 0;
        while i < pages {
            let pa = RAM_BASE + i * 2 * 1024 * 1024;
            (*table_at(l1_ram)).0[i] = leaf(pa, KERNEL_LEAF);
            i += 1;
        }
        let mmio_idx = MMIO_BASE >> 21;
        (*table_at(l1_mmio)).0[mmio_idx] = leaf(MMIO_BASE, KERNEL_LEAF);

        KERNEL_ROOT = root;
        POOL_USED = KERNEL_PAGES;
    }
    enable_kernel();
}

fn pte_addr(pte: u64) -> usize {
    (((pte >> 10) & ((1u64 << 44) - 1)) << 12) as usize
}

fn write_satp(root_pa: usize) {
    let satp = (8u64 << 60) | (((root_pa as u64) >> 12) & ((1u64 << 44) - 1));
    unsafe {
        // No `nomem` here: the compiler must not move a memory access across
        // the MMU switch.
        asm!("csrw satp, {}", "sfence.vma zero, zero", in(reg) satp, options(nostack));
    }
}

pub fn enable_kernel() {
    unsafe {
        let root_pa = virt_to_phys(table_at(KERNEL_ROOT) as usize);
        write_satp(root_pa);
    }
}

pub fn switch_to_kernel() {
    enable_kernel();
}

/// Switch satp to a guest root previously returned by `build_guest`.
pub fn switch_to_guest(root_idx: usize) {
    unsafe {
        let root_pa = virt_to_phys(table_at(root_idx) as usize);
        write_satp(root_pa);
    }
}

fn read_satp() -> u64 {
    let v: u64;
    unsafe { asm!("csrr {}, satp", out(reg) v, options(nomem, nostack)) };
    v
}

pub fn mode() -> u64 {
    read_satp() >> 60
}

#[derive(Clone, Copy)]
pub struct GuestPage {
    pub va: usize,
    pub perms: u64, // PTE_R/PTE_W/PTE_X; U, A, D are added by the builder
}

/// Build a fresh guest address space: supervisor-only kernel identity map,
/// guest window unmapped except the listed pages, which are U=1.
/// Returns the pool index to pass to `switch_to_guest`.
pub fn build_guest(pages: &[GuestPage]) -> Result<usize, &'static str> {
    unsafe {
        POOL_USED = KERNEL_PAGES;
        let root = alloc_table().ok_or("ENOMEM: guest root")?;
        let l1_ram = alloc_table().ok_or("ENOMEM: guest ram l1")?;
        let l1_mmio = alloc_table().ok_or("ENOMEM: guest mmio l1")?;

        (*table_at(root)).0[2] = nonleaf(l1_ram);
        (*table_at(root)).0[0] = nonleaf(l1_mmio);

        let win_first = (GUEST_BASE - RAM_BASE) >> 21;
        let win_last = (GUEST_TOP - RAM_BASE - 1) >> 21;
        let ram_pages = RAM_SIZE / (2 * 1024 * 1024);
        let mut i = 0;
        while i < ram_pages {
            if i < win_first || i > win_last {
                let pa = RAM_BASE + i * 2 * 1024 * 1024;
                (*table_at(l1_ram)).0[i] = leaf(pa, KERNEL_LEAF);
            }
            i += 1;
        }
        (*table_at(l1_mmio)).0[MMIO_BASE >> 21] = leaf(MMIO_BASE, KERNEL_LEAF);

        for p in pages {
            if p.va < GUEST_BASE || p.va >= GUEST_TOP || p.va & (PAGE_SIZE - 1) != 0 {
                return Err("EFAULT: guest page outside its window");
            }
            let li = (p.va - RAM_BASE) >> 21;
            let entry = (*table_at(l1_ram)).0[li];
            let l0: *mut Table = if entry == 0 {
                let t = alloc_table().ok_or("ENOMEM: guest l0")?;
                (*table_at(l1_ram)).0[li] = nonleaf(t);
                table_at(t)
            } else {
                phys_to_virt(pte_addr(entry)) as *mut Table
            };
            let mut perms = p.perms & (PTE_R | PTE_W | PTE_X);
            if perms & PTE_W != 0 {
                perms |= PTE_R; // W without R is a reserved encoding
            }
            if perms & (PTE_R | PTE_X) == 0 {
                perms |= PTE_R;
            }
            let flags = PTE_U | PTE_A | PTE_D | perms;
            let idx = (p.va >> 12) & 511;
            let old = (*l0).0[idx];
            if old & PTE_V != 0 {
                // two segments sharing a page: permissions are the union
                (*l0).0[idx] = old | flags;
            } else {
                (*l0).0[idx] = leaf(virt_to_phys(p.va), flags);
            }
        }
        Ok(root)
    }
}

fn walk(root_pa: usize, va: usize) -> Option<u64> {
    let root = phys_to_virt(root_pa) as *const Table;
    let e2 = unsafe { (*root).0[(va >> 30) & 511] };
    if e2 & PTE_V == 0 {
        return None;
    }
    if e2 & (PTE_R | PTE_W | PTE_X) != 0 {
        return Some(e2);
    }
    let l1 = phys_to_virt(pte_addr(e2)) as *const Table;
    let e1 = unsafe { (*l1).0[(va >> 21) & 511] };
    if e1 & PTE_V == 0 {
        return None;
    }
    if e1 & (PTE_R | PTE_W | PTE_X) != 0 {
        return Some(e1);
    }
    let l0 = phys_to_virt(pte_addr(e1)) as *const Table;
    let e0 = unsafe { (*l0).0[(va >> 12) & 511] };
    if e0 & PTE_V == 0 {
        return None;
    }
    Some(e0)
}

/// Can S-mode copy `len` bytes from a guest pointer? Requires every page to be
/// present with U=1 and readable. Used by write(2) instead of trusting a raw
/// pointer: otherwise the guest could ask the kernel to print kernel memory.
pub fn user_range_ok(va: usize, len: usize) -> bool {
    if len == 0 {
        return false;
    }
    let end = match va.checked_add(len) {
        Some(e) => e,
        None => return false,
    };
    if va < GUEST_BASE || end > GUEST_TOP {
        return false;
    }
    let root_pa = ((read_satp() & ((1u64 << 44) - 1)) << 12) as usize;
    let mut a = va & !(PAGE_SIZE - 1);
    while a < end {
        match walk(root_pa, a) {
            Some(pte) => {
                if pte & (PTE_V | PTE_U) != (PTE_V | PTE_U) {
                    return false;
                }
                if pte & (PTE_R | PTE_X) == 0 {
                    return false;
                }
            }
            None => return false,
        }
        a += PAGE_SIZE;
    }
    true
}
