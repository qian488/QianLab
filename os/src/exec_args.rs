use crate::elf::{STACK_SIZE, STACK_TOP};
use crate::memory::{Memory, UserRoot};

const MAX_ARGS: usize = 8;
const MAX_BYTES: usize = 256;
const WORD_SIZE: usize = 8;
const RECORD_SIZE: usize = 2 * WORD_SIZE;
const STACK_ALIGNMENT: u64 = 16;
const E2BIG: i64 = -7;
const EFAULT: i64 = -14;
const EINVAL: i64 = -22;

const _: () = assert!(MAX_BYTES as u64 + (MAX_ARGS + 3) as u64 * 8 + STACK_ALIGNMENT <= STACK_SIZE);

pub(crate) struct ExecArgs {
    bytes: [u8; MAX_BYTES],
    offsets: [usize; MAX_ARGS],
    size: usize,
    argc: usize,
}

impl ExecArgs {
    pub(crate) fn read(
        memory: &Memory,
        root: u64,
        records_address: u64,
        argc: u64,
    ) -> Result<Self, i64> {
        if argc > MAX_ARGS as u64 {
            return Err(E2BIG);
        }
        let mut args = Self {
            bytes: [0; MAX_BYTES],
            offsets: [0; MAX_ARGS],
            size: 0,
            argc: argc as usize,
        };
        if argc == 0 {
            return Ok(args);
        }
        let mut records = [0; MAX_ARGS * RECORD_SIZE];
        let records = &mut records[..args.argc * RECORD_SIZE];
        memory
            .copy_from_user(root, records_address, records)
            .map_err(|()| EFAULT)?;
        for (index, record) in records.as_chunks::<RECORD_SIZE>().0.iter().enumerate() {
            let [address, length] = record.as_chunks::<WORD_SIZE>().0 else {
                unreachable!("each argument record holds two words");
            };
            let address = u64::from_le_bytes(*address);
            let length = u64::from_le_bytes(*length);
            if length >= (MAX_BYTES - args.size) as u64 {
                return Err(E2BIG);
            }
            let end = args.size + length as usize;
            let bytes = &mut args.bytes[args.size..end];
            if !bytes.is_empty() {
                memory
                    .copy_from_user(root, address, bytes)
                    .map_err(|()| EFAULT)?;
                if bytes.contains(&0) {
                    return Err(EINVAL);
                }
            }
            args.offsets[index] = args.size;
            args.size = end + 1; // The zeroed buffer already supplies the terminator.
        }
        Ok(args)
    }

    pub(crate) fn count(&self) -> usize {
        self.argc
    }

    pub(crate) fn write_stack(
        &self,
        memory: &mut Memory,
        root: &UserRoot,
    ) -> Result<u64, &'static str> {
        let strings = STACK_TOP - self.size as u64;
        let mut frame = [0; (MAX_ARGS + 3) * WORD_SIZE];
        let frame = &mut frame[..(self.argc + 3) * WORD_SIZE];
        let words = frame.as_chunks_mut::<WORD_SIZE>().0;
        words[0] = (self.argc as u64).to_le_bytes();
        for (word, offset) in words[1..1 + self.argc].iter_mut().zip(&self.offsets) {
            *word = (strings + *offset as u64).to_le_bytes();
        }
        let stack = (strings - frame.len() as u64) & !(STACK_ALIGNMENT - 1);
        memory
            .copy_to_task(root, strings, &self.bytes[..self.size], 0)
            .and_then(|()| memory.copy_to_task(root, stack, frame, 0))
            .map_err(|()| "ELF argument stack is not writable")?;
        Ok(stack)
    }
}
