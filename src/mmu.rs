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

pub const POOL_PAGES: usize = 64;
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
/// One bit per pool table: 1 = in use. A guest gets a root plus its L1/L0
/// tables and gives all of them back when it exits or is cancelled.
static mut POOL_USED_BITS: u64 = 0;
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
    let mut idx = 0usize;
    while idx < POOL_PAGES {
        let bit = 1u64 << idx;
        if POOL_USED_BITS & bit == 0 {
            POOL_USED_BITS |= bit;
            let t = table_at(idx);
            core::ptr::write_bytes(t as *mut u8, 0, PAGE_SIZE);
            return Some(idx);
        }
        idx += 1;
    }
    None
}

/// Number of page-table pages currently allocated from the static pool.
pub fn pool_used() -> usize {
    let bits = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(POOL_USED_BITS)) };
    let mut n = 0usize;
    let mut i = 0;
    while i < POOL_PAGES {
        if bits & (1u64 << i) != 0 {
            n += 1;
        }
        i += 1;
    }
    n
}

pub fn pool_capacity() -> usize {
    POOL_PAGES
}

pub fn kernel_pages() -> usize {
    KERNEL_PAGES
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
        let root = match alloc_table() {
            Some(r) => r,
            None => return Err("ENOMEM: guest root"),
        };
        let l1_ram = match alloc_table() {
            Some(r) => r,
            None => {
                free_guest(root);
                return Err("ENOMEM: guest ram l1");
            }
        };
        (*table_at(root)).0[2] = nonleaf(l1_ram);

        let l1_mmio = match alloc_table() {
            Some(r) => r,
            None => {
                free_guest(root);
                return Err("ENOMEM: guest mmio l1");
            }
        };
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
                free_guest(root);
                return Err("EFAULT: guest page outside its window");
            }
            let li = (p.va - RAM_BASE) >> 21;
            let entry = (*table_at(l1_ram)).0[li];
            let l0: *mut Table = if entry == 0 {
                let t = match alloc_table() {
                    Some(t) => t,
                    None => {
                        free_guest(root);
                        return Err("ENOMEM: guest l0");
                    }
                };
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

/// Map a page-table virtual address back to its pool slot (identity map).
unsafe fn pool_index_of(addr: usize) -> Option<usize> {
    let base = core::ptr::addr_of!(POOL) as usize;
    if addr < base || addr >= base + POOL_PAGES * PAGE_SIZE {
        return None;
    }
    let idx = (addr - base) / PAGE_SIZE;
    if idx < POOL_PAGES {
        Some(idx)
    } else {
        None
    }
}

/// Return every page-table page of a guest address space to the static pool.
/// Walks the tree the builder made: root -> L1 (RAM, MMIO) -> L0. The kernel
/// tree itself is never freed. Returns the number of pages released (0 if the
/// root was not a live guest root).
pub fn free_guest(root_idx: usize) -> usize {
    unsafe {
        if root_idx >= POOL_PAGES || root_idx == KERNEL_ROOT {
            return 0;
        }
        let root_bit = 1u64 << root_idx;
        if POOL_USED_BITS & root_bit == 0 {
            return 0;
        }
        let mut bits = POOL_USED_BITS;
        let mut freed = 0usize;
        let root = table_at(root_idx);
        let mut i = 0usize;
        while i < 512 {
            let e = (*root).0[i];
            if e & PTE_V != 0 && (e & (PTE_R | PTE_W | PTE_X)) == 0 {
                let l1_addr = phys_to_virt(pte_addr(e));
                if let Some(l1_idx) = pool_index_of(l1_addr) {
                    if l1_idx != KERNEL_ROOT && bits & (1u64 << l1_idx) != 0 {
                        let l1 = l1_addr as *mut Table;
                        let mut j = 0usize;
                        while j < 512 {
                            let e1 = (*l1).0[j];
                            if e1 & PTE_V != 0 && (e1 & (PTE_R | PTE_W | PTE_X)) == 0 {
                                let l0_addr = phys_to_virt(pte_addr(e1));
                                if let Some(l0_idx) = pool_index_of(l0_addr) {
                                    if l0_idx != KERNEL_ROOT && bits & (1u64 << l0_idx) != 0 {
                                        core::ptr::write_bytes(l0_addr as *mut u8, 0, PAGE_SIZE);
                                        bits &= !(1u64 << l0_idx);
                                        freed += 1;
                                    }
                                }
                            }
                            j += 1;
                        }
                        core::ptr::write_bytes(l1_addr as *mut u8, 0, PAGE_SIZE);
                        bits &= !(1u64 << l1_idx);
                        freed += 1;
                    }
                }
            }
            i += 1;
        }
        core::ptr::write_bytes(root as *mut u8, 0, PAGE_SIZE);
        bits &= !root_bit;
        POOL_USED_BITS = bits;
        freed + 1
    }
}


/// Add one 4 KiB mapping to an existing guest address space, allocating an L0
/// table when this 2 MiB region has none yet. Used when brk/mmap hand a page
/// to a running guest: the page tables are static, but the mapping is not.
pub fn map_guest_page(root_idx: usize, va: usize, perms: u64) -> Result<(), &'static str> {
    unsafe {
        if root_idx >= POOL_PAGES || root_idx == KERNEL_ROOT {
            return Err("EINVAL: not a guest root");
        }
        if va < GUEST_BASE || va >= GUEST_TOP || va & (PAGE_SIZE - 1) != 0 {
            return Err("EFAULT: guest page outside its window");
        }
        if POOL_USED_BITS & (1u64 << root_idx) == 0 {
            return Err("EINVAL: guest root is free");
        }
        let root = table_at(root_idx);
        let ri = (va >> 30) & 511;
        let e2 = (*root).0[ri];
        if e2 & PTE_V == 0 || e2 & (PTE_R | PTE_W | PTE_X) != 0 {
            return Err("EFAULT: guest has no l1 for this va");
        }
        let l1 = phys_to_virt(pte_addr(e2)) as *mut Table;
        let li = (va >> 21) & 511;
        let e1 = (*l1).0[li];
        let l0: *mut Table = if e1 & PTE_V == 0 {
            match alloc_table() {
                Some(t) => {
                    (*l1).0[li] = nonleaf(t);
                    table_at(t)
                }
                None => return Err("ENOMEM: guest l0"),
            }
        } else if e1 & (PTE_R | PTE_W | PTE_X) != 0 {
            return Err("EFAULT: huge leaf inside guest window");
        } else {
            phys_to_virt(pte_addr(e1)) as *mut Table
        };
        let mut perms = perms & (PTE_R | PTE_W | PTE_X);
        if perms & PTE_W != 0 {
            perms |= PTE_R;
        }
        if perms & (PTE_R | PTE_X) == 0 {
            perms |= PTE_R;
        }
        let flags = PTE_U | PTE_A | PTE_D | perms;
        let idx = (va >> 12) & 511;
        let old = (*l0).0[idx];
        if old & PTE_V != 0 {
            (*l0).0[idx] = old | flags;
        } else {
            (*l0).0[idx] = leaf(virt_to_phys(va), flags);
        }
        asm!("sfence.vma zero, zero", options(nostack));
        Ok(())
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

/// Same check for a buffer the kernel will write into: every page must be
/// present, U=1 and writable. A syscall like uname(2) must not be a lever for
/// the guest to overwrite a read-only page or the kernel's own memory.
pub fn user_range_writable(va: usize, len: usize) -> bool {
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
                if pte & (PTE_W | PTE_R) != (PTE_W | PTE_R) {
                    return false;
                }
            }
            None => return false,
        }
        a += PAGE_SIZE;
    }
    true
}
