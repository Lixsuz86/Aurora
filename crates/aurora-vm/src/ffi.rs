//! C ABI compatibility layer for Aurora.
//!
//! Aurora's low-level `extern "C"` declarations are resolved against a set of
//! host-provided functions that follow C calling conventions and operate on
//! the VM's linear memory as raw byte buffers (`u8*`). This gives Aurora
//! programs a stable, zero-copy bridge to C-style APIs without exposing Rust
//! references across the language boundary.
//!
//! The functions registered here mirror a small, portable subset of libc:
//! allocation (`malloc`, `calloc`, `realloc`), memory (`memcpy`, `memset`,
//! `memcmp`), strings (`strlen`, `strcmp`, `strcpy`, `atoi`, `atof`) and
//! integer helpers (`abs`, `labs`). Applications can additionally register
//! their own host functions through [`Vm::define_native`].

// Native functions share a single `Result`-returning ABI; some C shims cannot
// fail but still return `Ok(...)` for uniformity.
#![allow(clippy::unnecessary_wraps)]

use crate::value::Value;
use crate::vm::{Vm, VmError};

/// Registers the C ABI compatibility shims on `vm`.
pub fn register(vm: &mut Vm) {
    // Allocation
    vm.define_native("malloc", Some(1), native_malloc);
    vm.define_native("calloc", Some(2), native_calloc);
    vm.define_native("realloc", Some(2), native_realloc);
    vm.define_native("free", Some(1), native_free);

    // Raw memory
    vm.define_native("memcpy", Some(3), native_memcpy);
    vm.define_native("memmove", Some(3), native_memcpy);
    vm.define_native("memset", Some(3), native_memset);
    vm.define_native("memcmp", Some(3), native_memcmp);

    // Strings
    vm.define_native("strlen", Some(1), native_strlen);
    vm.define_native("strcmp", Some(2), native_strcmp);
    vm.define_native("strcpy", Some(2), native_strcpy);
    vm.define_native("atoi", Some(1), native_atoi);
    vm.define_native("atof", Some(1), native_atof);

    // Integer helpers
    vm.define_native("abs", Some(1), native_c_abs);
    vm.define_native("labs", Some(1), native_c_abs);
    vm.define_native("llabs", Some(1), native_c_abs);

    // Convenience helpers for interacting with NUL-terminated buffers.
    vm.define_native("cstr_from", Some(2), native_cstr_from);
    vm.define_native("cstr_to_string", Some(1), native_cstr_to_string);
}

fn arg(args: &[Value], index: usize) -> Result<&Value, VmError> {
    args.get(index).ok_or(VmError::InvalidArity {
        expected: index + 1,
        found: args.len(),
    })
}

fn as_size(value: &Value) -> Result<usize, VmError> {
    let int = value.as_int()?;
    if int < 0 {
        return Err(VmError::RuntimeError(format!(
            "expected a non-negative size, found {int}"
        )));
    }
    Ok(int as usize)
}

fn as_count(value: &Value) -> Result<usize, VmError> {
    as_size(value)
}

/// `malloc(size)` — allocates `size` bytes of linear memory.
fn native_malloc(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let size = as_size(arg(args, 0)?)?;
    Ok(Value::Pointer(vm.memory.allocate(size, 8)))
}

/// `calloc(count, size)` — allocates zeroed memory for `count * size` bytes.
fn native_calloc(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let count = as_count(arg(args, 0)?)?;
    let size = as_size(arg(args, 1)?)?;
    let total = count
        .checked_mul(size)
        .ok_or_else(|| VmError::RuntimeError("calloc: size overflow".into()))?;
    Ok(Value::Pointer(vm.memory.allocate(total, 8)))
}

/// `realloc(ptr, size)` — resizes an allocation, preserving its contents.
fn native_realloc(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    let size = as_size(arg(args, 1)?)?;
    if ptr == 0 {
        return Ok(Value::Pointer(vm.memory.allocate(size, 8)));
    }
    let new_ptr = vm.memory.realloc(ptr, size, 8)?;
    Ok(Value::Pointer(new_ptr))
}

/// `free(ptr)` — releases an allocation.
fn native_free(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    vm.memory.free(ptr);
    Ok(Value::Nil)
}

/// `memcpy(dst, src, n)` — copies `n` bytes and returns `dst`.
fn native_memcpy(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let dst = arg(args, 0)?.as_ptr()?;
    let src = arg(args, 1)?.as_ptr()?;
    let len = as_size(arg(args, 2)?)?;
    let bytes = vm.memory.read_bytes(src, len)?.to_vec();
    vm.memory.write_bytes(dst, &bytes)?;
    Ok(Value::Pointer(dst))
}

/// `memset(dst, byte, n)` — fills `n` bytes with `byte` and returns `dst`.
fn native_memset(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let dst = arg(args, 0)?.as_ptr()?;
    let byte = arg(args, 1)?.as_int()? as u8;
    let len = as_size(arg(args, 2)?)?;
    vm.memory.write_bytes(dst, &vec![byte; len])?;
    Ok(Value::Pointer(dst))
}

/// `memcmp(a, b, n)` — lexicographically compares two byte ranges.
fn native_memcmp(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let left = arg(args, 0)?.as_ptr()?;
    let right = arg(args, 1)?.as_ptr()?;
    let len = as_size(arg(args, 2)?)?;
    let a = vm.memory.read_bytes(left, len)?.to_vec();
    let b = vm.memory.read_bytes(right, len)?.to_vec();
    Ok(Value::Int(compare_bytes(&a, &b)))
}

/// `strlen(ptr)` — returns the length of a NUL-terminated string in bytes.
fn native_strlen(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    #[allow(clippy::cast_possible_wrap)]
    let len = vm.memory.read_cstring(ptr)?.len() as i64;
    Ok(Value::Int(len))
}

/// `strcmp(a, b)` — compares two NUL-terminated strings.
fn native_strcmp(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let left = vm.memory.read_cstring(arg(args, 0)?.as_ptr()?)?;
    let right = vm.memory.read_cstring(arg(args, 1)?.as_ptr()?)?;
    Ok(Value::Int(compare_bytes(left.as_bytes(), right.as_bytes())))
}

/// `strcpy(dst, src)` — copies a NUL-terminated string and returns `dst`.
fn native_strcpy(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let dst = arg(args, 0)?.as_ptr()?;
    let src: String = vm.memory.read_cstring(arg(args, 1)?.as_ptr()?)?;
    vm.memory.write_cstring(dst, &src)?;
    Ok(Value::Pointer(dst))
}

/// `atoi(ptr)` — parses a NUL-terminated string as an integer (0 on failure).
fn native_atoi(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = vm.memory.read_cstring(arg(args, 0)?.as_ptr()?)?;
    Ok(Value::Int(text.trim().parse::<i64>().unwrap_or(0)))
}

/// `atof(ptr)` — parses a NUL-terminated string as a float (0.0 on failure).
fn native_atof(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let text = vm.memory.read_cstring(arg(args, 0)?.as_ptr()?)?;
    Ok(Value::Float(text.trim().parse::<f64>().unwrap_or(0.0)))
}

/// `abs(x)` / `labs(x)` / `llabs(x)` — absolute value of a 64-bit integer.
fn native_c_abs(_vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let value = arg(args, 0)?.as_int()?;
    Ok(Value::Int(value.checked_abs().unwrap_or(value)))
}

/// `cstr_from(ptr, text)` — writes `text` plus a trailing NUL at `ptr`.
fn native_cstr_from(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    let text = match arg(args, 1)? {
        Value::String(s) => (**s).clone(),
        other => other.to_string(),
    };
    vm.memory.write_cstring(ptr, &text)?;
    Ok(Value::Pointer(ptr))
}

/// `cstr_to_string(ptr)` — reads a NUL-terminated string.
fn native_cstr_to_string(vm: &mut Vm, args: &[Value]) -> Result<Value, VmError> {
    let ptr = arg(args, 0)?.as_ptr()?;
    Ok(Value::from(vm.memory.read_cstring(ptr)?))
}

fn compare_bytes(left: &[u8], right: &[u8]) -> i64 {
    match left.cmp(right) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compare_bytes() {
        assert_eq!(compare_bytes(b"abc", b"abc"), 0);
        assert_eq!(compare_bytes(b"abc", b"abd"), -1);
        assert_eq!(compare_bytes(b"z", b"a"), 1);
    }
}
