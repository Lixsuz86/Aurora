//! Simulated Linear Memory for low-level pointer and allocation operations.

use std::collections::HashMap;
use thiserror::Error;

/// Errors occurring during low-level memory operations.
#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum MemoryError {
    #[error("Null pointer dereference: attempted to access address 0x0")]
    NullPointerDereference,
    #[error("Memory access out of bounds: address 0x{address:08x} for size {size} bytes")]
    OutOfBounds { address: usize, size: usize },
    #[error(
        "Unaligned memory access: address 0x{address:08x} is not aligned to {alignment} bytes"
    )]
    Unaligned { address: usize, alignment: usize },
}

/// Simulated Linear Memory with boundary checking and safe emulation of raw pointers.
#[derive(Debug, Clone)]
pub struct LinearMemory {
    bytes: Vec<u8>,
    base_address: usize,
    free_offset: usize,
    /// Tracks the requested size of each live allocation, keyed by address.
    allocations: HashMap<usize, usize>,
}

impl Default for LinearMemory {
    fn default() -> Self {
        Self::new(64 * 1024) // Default 64 KB initial memory
    }
}

impl LinearMemory {
    /// Creates a new linear memory space with specified initial capacity.
    /// Base address starts at 0x1000 to cleanly catch null pointer dereferences (0x0).
    pub fn new(initial_capacity: usize) -> Self {
        let capacity = initial_capacity.max(4096);
        Self {
            bytes: vec![0; capacity],
            base_address: 0x1000,
            free_offset: 0,
            allocations: HashMap::new(),
        }
    }

    /// Allocates `size` bytes aligned to `align` boundary.
    pub fn allocate(&mut self, size: usize, align: usize) -> usize {
        let align = align.max(1);
        let remainder = self.free_offset % align;
        if remainder != 0 {
            self.free_offset += align - remainder;
        }

        let addr = self.base_address + self.free_offset;
        self.free_offset += size;

        // Automatically expand backing memory if needed
        if self.free_offset > self.bytes.len() {
            let new_size = (self.free_offset * 2).max(self.bytes.len() * 2);
            self.bytes.resize(new_size, 0);
        }

        self.allocations.insert(addr, size);
        addr
    }

    /// Deallocates memory at `ptr` (linear bump allocator placeholder).
    ///
    /// The bump allocator does not reclaim the region, but the allocation is
    /// forgotten so that later `realloc` calls do not copy stale data.
    pub fn free(&mut self, ptr: usize) {
        self.allocations.remove(&ptr);
    }

    /// Returns the requested size of a live allocation, if tracked.
    #[must_use]
    pub fn allocation_size(&self, ptr: usize) -> Option<usize> {
        self.allocations.get(&ptr).copied()
    }

    /// Resizes an allocation, copying `min(old_size, new_size)` bytes to the
    /// new region. Returns the new address.
    pub fn realloc(
        &mut self,
        ptr: usize,
        new_size: usize,
        align: usize,
    ) -> Result<usize, MemoryError> {
        let old_size = self.allocations.get(&ptr).copied().unwrap_or(0);
        let new_ptr = self.allocate(new_size, align);
        let copy_len = old_size.min(new_size);
        if copy_len > 0 {
            let src = self.get_offset(ptr, copy_len)?;
            let dst = self.get_offset(new_ptr, copy_len)?;
            let chunk = self.bytes[src..src + copy_len].to_vec();
            self.bytes[dst..dst + copy_len].copy_from_slice(&chunk);
        }
        self.allocations.remove(&ptr);
        Ok(new_ptr)
    }

    /// Reads `len` raw bytes starting at `addr`.
    pub fn read_bytes(&self, addr: usize, len: usize) -> Result<&[u8], MemoryError> {
        let offset = self.get_offset(addr, len)?;
        Ok(&self.bytes[offset..offset + len])
    }

    /// Writes `data` raw bytes starting at `addr`.
    pub fn write_bytes(&mut self, addr: usize, data: &[u8]) -> Result<(), MemoryError> {
        let offset = self.get_offset(addr, data.len())?;
        self.bytes[offset..offset + data.len()].copy_from_slice(data);
        Ok(())
    }

    /// Reads a NUL-terminated C string starting at `addr`.
    pub fn read_cstring(&self, addr: usize) -> Result<String, MemoryError> {
        let mut offset = self.get_offset(addr, 1)?;
        let mut bytes = Vec::new();
        while let Some(&byte) = self.bytes.get(offset) {
            if byte == 0 {
                return Ok(String::from_utf8_lossy(&bytes).into_owned());
            }
            bytes.push(byte);
            offset += 1;
        }
        Err(MemoryError::OutOfBounds {
            address: addr,
            size: bytes.len() + 1,
        })
    }

    /// Writes a C string (with a trailing NUL) starting at `addr`.
    pub fn write_cstring(&mut self, addr: usize, text: &str) -> Result<(), MemoryError> {
        let mut data = text.as_bytes().to_vec();
        data.push(0);
        self.write_bytes(addr, &data)
    }

    /// Translates raw memory address to internal byte slice offset.
    fn get_offset(&self, addr: usize, size: usize) -> Result<usize, MemoryError> {
        if addr == 0 {
            return Err(MemoryError::NullPointerDereference);
        }

        if addr < self.base_address {
            return Err(MemoryError::OutOfBounds {
                address: addr,
                size,
            });
        }

        let offset = addr - self.base_address;
        if offset.checked_add(size).is_none() || offset + size > self.bytes.len() {
            return Err(MemoryError::OutOfBounds {
                address: addr,
                size,
            });
        }

        Ok(offset)
    }

    /// Reads a single byte (`u8`).
    pub fn read_u8(&self, addr: usize) -> Result<u8, MemoryError> {
        let offset = self.get_offset(addr, 1)?;
        Ok(self.bytes[offset])
    }

    /// Writes a single byte (`u8`).
    pub fn write_u8(&mut self, addr: usize, val: u8) -> Result<(), MemoryError> {
        let offset = self.get_offset(addr, 1)?;
        self.bytes[offset] = val;
        Ok(())
    }

    /// Reads a 64-bit signed integer (`i64`) little-endian.
    pub fn read_i64(&self, addr: usize) -> Result<i64, MemoryError> {
        let offset = self.get_offset(addr, 8)?;
        let chunk: [u8; 8] =
            self.bytes[offset..offset + 8]
                .try_into()
                .map_err(|_| MemoryError::OutOfBounds {
                    address: addr,
                    size: 8,
                })?;
        Ok(i64::from_le_bytes(chunk))
    }

    /// Writes a 64-bit signed integer (`i64`) little-endian.
    pub fn write_i64(&mut self, addr: usize, val: i64) -> Result<(), MemoryError> {
        let offset = self.get_offset(addr, 8)?;
        self.bytes[offset..offset + 8].copy_from_slice(&val.to_le_bytes());
        Ok(())
    }

    /// Reads a 64-bit unsigned integer (`u64`) little-endian.
    pub fn read_u64(&self, addr: usize) -> Result<u64, MemoryError> {
        let offset = self.get_offset(addr, 8)?;
        let chunk: [u8; 8] =
            self.bytes[offset..offset + 8]
                .try_into()
                .map_err(|_| MemoryError::OutOfBounds {
                    address: addr,
                    size: 8,
                })?;
        Ok(u64::from_le_bytes(chunk))
    }

    /// Writes a 64-bit unsigned integer (`u64`) little-endian.
    pub fn write_u64(&mut self, addr: usize, val: u64) -> Result<(), MemoryError> {
        let offset = self.get_offset(addr, 8)?;
        self.bytes[offset..offset + 8].copy_from_slice(&val.to_le_bytes());
        Ok(())
    }

    /// Reads a 64-bit float (`f64`) little-endian.
    pub fn read_f64(&self, addr: usize) -> Result<f64, MemoryError> {
        let offset = self.get_offset(addr, 8)?;
        let chunk: [u8; 8] =
            self.bytes[offset..offset + 8]
                .try_into()
                .map_err(|_| MemoryError::OutOfBounds {
                    address: addr,
                    size: 8,
                })?;
        Ok(f64::from_le_bytes(chunk))
    }

    /// Writes a 64-bit float (`f64`) little-endian.
    pub fn write_f64(&mut self, addr: usize, val: f64) -> Result<(), MemoryError> {
        let offset = self.get_offset(addr, 8)?;
        self.bytes[offset..offset + 8].copy_from_slice(&val.to_le_bytes());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_memory_allocation_and_read_write() {
        let mut mem = LinearMemory::new(1024);
        let ptr = mem.allocate(8, 8);
        assert_eq!(ptr, 0x1000);

        mem.write_i64(ptr, 1337).unwrap();
        assert_eq!(mem.read_i64(ptr).unwrap(), 1337);

        let ptr2 = mem.allocate(8, 8);
        assert_eq!(ptr2, 0x1008);
        mem.write_f64(ptr2, 3.14159).unwrap();
        assert!((mem.read_f64(ptr2).unwrap() - 3.14159).abs() < 1e-5);
    }

    #[test]
    fn test_realloc_copies_existing_bytes() {
        let mut mem = LinearMemory::new(1024);
        let ptr = mem.allocate(8, 8);
        mem.write_i64(ptr, 0x1122_3344).unwrap();

        let grown = mem.realloc(ptr, 32, 8).unwrap();
        assert_ne!(grown, ptr);
        assert_eq!(mem.read_i64(grown).unwrap(), 0x1122_3344);
        assert_eq!(mem.allocation_size(grown), Some(32));
        assert_eq!(mem.allocation_size(ptr), None);
    }

    #[test]
    fn test_cstring_roundtrip() {
        let mut mem = LinearMemory::new(256);
        let ptr = mem.allocate(16, 8);
        mem.write_cstring(ptr, "aurora").unwrap();
        assert_eq!(mem.read_cstring(ptr).unwrap(), "aurora");
        assert_eq!(mem.read_u8(ptr + 6).unwrap(), 0);
    }

    #[test]
    fn test_null_pointer_dereference() {
        let mut mem = LinearMemory::new(1024);
        assert_eq!(mem.read_i64(0), Err(MemoryError::NullPointerDereference));
        assert_eq!(
            mem.write_i64(0, 42),
            Err(MemoryError::NullPointerDereference)
        );
    }
}
