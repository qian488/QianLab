extern crate alloc;

use alloc::vec::Vec;

const COUNT_MASK: u64 = 0xfff;

/// Only multiply referenced frames need entries. Alignment leaves space for
/// the reference count in the low bits of each physical address.
#[derive(Default)]
pub(super) struct SharedFrames(Vec<u64>);

impl SharedFrames {
    pub(super) fn references(&self, physical: u64) -> usize {
        self.index(physical)
            .map_or(1, |index| (self.0[index] & COUNT_MASK) as usize)
    }

    pub(super) fn contains(&self, physical: u64) -> bool {
        self.index(physical).is_ok()
    }

    pub(super) fn retain(&mut self, physical: u64) -> Result<(), &'static str> {
        match self.index(physical) {
            Ok(index) => {
                let entry = &mut self.0[index];
                assert!(*entry & COUNT_MASK < COUNT_MASK);
                *entry += 1;
            }
            Err(index) => {
                self.0
                    .try_reserve(1)
                    .map_err(|_| "shared frame reference allocation failed")?;
                self.0.insert(index, physical | 2);
            }
        }
        Ok(())
    }

    /// Returns whether the final reference was dropped and the frame can be freed.
    pub(super) fn release(&mut self, physical: u64) -> bool {
        let Ok(index) = self.index(physical) else {
            return true;
        };
        if self.0[index] & COUNT_MASK == 2 {
            self.0.remove(index);
        } else {
            self.0[index] -= 1;
        }
        false
    }

    fn index(&self, physical: u64) -> Result<usize, usize> {
        self.0
            .binary_search_by_key(&physical, |entry| entry & !COUNT_MASK)
    }
}
