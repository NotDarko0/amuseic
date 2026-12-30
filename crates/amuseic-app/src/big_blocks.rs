//! Gives large freed blocks straight back to macOS. Its allocator keeps them, which left
//! over 100 MB behind after the library loaded. Linux and Windows already do this.

use std::alloc::{GlobalAlloc, Layout, System};
use std::ptr::null_mut;

const BIG: usize = 1024 * 1024;
// mmap promises no more than this on every Mac; Intel pages are 4 KB.
const MAX_ALIGN: usize = 4096;

pub struct BigBlocks;

fn is_big(layout: &Layout) -> bool {
    layout.size() >= BIG && layout.align() <= MAX_ALIGN
}

// SAFETY: where a block came from depends only on its layout, which callers must repeat on
// `dealloc` and `realloc`. `mmap` returns zeroed, page-aligned memory.
unsafe impl GlobalAlloc for BigBlocks {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !is_big(&layout) {
            return unsafe { System.alloc(layout) };
        }
        let block = unsafe {
            libc::mmap(
                null_mut(),
                layout.size(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if block == libc::MAP_FAILED {
            null_mut()
        } else {
            block.cast()
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if is_big(&layout) {
            unsafe { self.alloc(layout) }
        } else {
            unsafe { System.alloc_zeroed(layout) }
        }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if is_big(&layout) {
            unsafe { libc::munmap(block.cast(), layout.size()) };
        } else {
            unsafe { System.dealloc(block, layout) };
        }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller guarantees `new_size` is valid for this alignment.
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        if !is_big(&layout) && !is_big(&new_layout) {
            return unsafe { System.realloc(block, layout, new_size) };
        }
        let moved = unsafe { self.alloc(new_layout) };
        if !moved.is_null() {
            unsafe {
                moved.copy_from_nonoverlapping(block, layout.size().min(new_size));
                self.dealloc(block, layout);
            }
        }
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contents_survive_growing_and_shrinking_across_the_limit() {
        for align in [1, 16, 4096, 65_536] {
            let sizes = [1000, BIG - 1, BIG, 3 * BIG + 7, BIG, 1000];
            let mut layout = Layout::from_size_align(sizes[0], align).unwrap();
            unsafe {
                let mut block = BigBlocks.alloc(layout);
                block.write_bytes(0, layout.size());
                for (round, size) in (0u8..).zip(sizes) {
                    block = BigBlocks.realloc(block, layout, size);
                    assert_eq!(block as usize % align, 0);
                    let kept = layout.size().min(size);
                    assert!((0..kept).all(|i| block.add(i).read() == round));
                    layout = Layout::from_size_align(size, align).unwrap();
                    block.write_bytes(round + 1, size);
                }
                BigBlocks.dealloc(block, layout);
            }
        }
    }

    #[test]
    fn zeroed_blocks_are_zero() {
        for size in [1000, 2 * BIG] {
            let layout = Layout::from_size_align(size, 8).unwrap();
            unsafe {
                let block = BigBlocks.alloc_zeroed(layout);
                assert!((0..size).all(|i| block.add(i).read() == 0));
                BigBlocks.dealloc(block, layout);
            }
        }
    }
}
