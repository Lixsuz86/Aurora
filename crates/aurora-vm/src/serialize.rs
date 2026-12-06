//! Binary serialization and deserialization for compiled Aurora Bytecode (`.aub`).

use crate::opcode::{CastKind, Chunk, OpCode};
use crate::value::{CompiledFunction, Value};
use std::io::{self, Read, Write};

const MAGIC_HEADER: &[u8; 4] = b"AUB\x01";

/// Serializes a compiled function and its bytecode chunk into binary format.
pub fn serialize_function(func: &CompiledFunction) -> io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(1024);
    buf.write_all(MAGIC_HEADER)?;

    // Name
    write_string(&mut buf, &func.name)?;
    // Arity
    buf.write_all(&(func.arity as u32).to_le_bytes())?;
    // Is unsafe
    buf.write_all(&[u8::from(func.is_unsafe)])?;

    // Constants
    let const_len = func.chunk.constants.len() as u32;
    buf.write_all(&const_len.to_le_bytes())?;
    for val in &func.chunk.constants {
        write_value(&mut buf, val)?;
    }

    // Opcodes
    let code_len = func.chunk.code.len() as u32;
    buf.write_all(&code_len.to_le_bytes())?;
    for op in &func.chunk.code {
        write_opcode(&mut buf, op)?;
    }

    // Line info
    let lines_len = func.chunk.lines.len() as u32;
    buf.write_all(&lines_len.to_le_bytes())?;
    for line in &func.chunk.lines {
        buf.write_all(&(*line as u32).to_le_bytes())?;
    }

    Ok(buf)
}

/// Deserializes a compiled function from binary bytecode bytes.
pub fn deserialize_function(mut bytes: &[u8]) -> io::Result<CompiledFunction> {
    let mut magic = [0u8; 4];
    bytes.read_exact(&mut magic)?;
    if &magic != MAGIC_HEADER {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid Aurora Bytecode (.aub) header",
        ));
    }

    let name = read_string(&mut bytes)?;
    let arity = read_u32(&mut bytes)? as usize;
    let mut is_unsafe_byte = [0u8; 1];
    bytes.read_exact(&mut is_unsafe_byte)?;
    let is_unsafe = is_unsafe_byte[0] != 0;

    // Constants
    let const_len = read_u32(&mut bytes)? as usize;
    let mut constants = Vec::with_capacity(const_len);
    for _ in 0..const_len {
        constants.push(read_value(&mut bytes)?);
    }

    // Opcodes
    let code_len = read_u32(&mut bytes)? as usize;
    let mut code = Vec::with_capacity(code_len);
    for _ in 0..code_len {
        code.push(read_opcode(&mut bytes)?);
    }

    // Line info
    let lines_len = read_u32(&mut bytes)? as usize;
    let mut lines = Vec::with_capacity(lines_len);
    for _ in 0..lines_len {
        lines.push(read_u32(&mut bytes)? as usize);
    }

    Ok(CompiledFunction {
        name,
        arity,
        chunk: Chunk {
            code,
            constants,
            lines,
        },
        is_unsafe,
    })
}

fn write_string(w: &mut Vec<u8>, s: &str) -> io::Result<()> {
    let len = s.len() as u32;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(s.as_bytes())
}

fn read_string(r: &mut &[u8]) -> io::Result<String> {
    let len = read_u32(r)? as usize;
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    String::from_utf8(buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn read_u32(r: &mut &[u8]) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn write_value(w: &mut Vec<u8>, val: &Value) -> io::Result<()> {
    match val {
        Value::Nil => w.write_all(&[0])?,
        Value::Bool(b) => {
            w.write_all(&[1])?;
            w.write_all(&[u8::from(*b)])?;
        }
        Value::Int(i) => {
            w.write_all(&[2])?;
            w.write_all(&i.to_le_bytes())?;
        }
        Value::Float(f) => {
            w.write_all(&[3])?;
            w.write_all(&f.to_le_bytes())?;
        }
        Value::String(s) => {
            w.write_all(&[4])?;
            write_string(w, s)?;
        }
        Value::Pointer(p) => {
            w.write_all(&[5])?;
            w.write_all(&(*p as u64).to_le_bytes())?;
        }
        Value::Function(func) => {
            w.write_all(&[6])?;
            let inner_bytes = serialize_function(func)?;
            let len = inner_bytes.len() as u32;
            w.write_all(&len.to_le_bytes())?;
            w.write_all(&inner_bytes)?;
        }
        _ => {
            w.write_all(&[0])?; // Fallback to Nil for non-serializable objects
        }
    }
    Ok(())
}

fn read_value(r: &mut &[u8]) -> io::Result<Value> {
    let mut tag = [0u8; 1];
    r.read_exact(&mut tag)?;
    match tag[0] {
        0 => Ok(Value::Nil),
        1 => {
            let mut b = [0u8; 1];
            r.read_exact(&mut b)?;
            Ok(Value::Bool(b[0] != 0))
        }
        2 => {
            let mut b = [0u8; 8];
            r.read_exact(&mut b)?;
            Ok(Value::Int(i64::from_le_bytes(b)))
        }
        3 => {
            let mut b = [0u8; 8];
            r.read_exact(&mut b)?;
            Ok(Value::Float(f64::from_le_bytes(b)))
        }
        4 => {
            let s = read_string(r)?;
            Ok(Value::from(s))
        }
        5 => {
            let mut b = [0u8; 8];
            r.read_exact(&mut b)?;
            Ok(Value::Pointer(u64::from_le_bytes(b) as usize))
        }
        6 => {
            let len = read_u32(r)? as usize;
            let mut inner_buf = vec![0u8; len];
            r.read_exact(&mut inner_buf)?;
            let func = deserialize_function(&inner_buf)?;
            Ok(Value::Function(std::rc::Rc::new(func)))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unknown Value serialization tag",
        )),
    }
}

fn write_opcode(w: &mut Vec<u8>, op: &OpCode) -> io::Result<()> {
    match op {
        OpCode::Constant(idx) => {
            w.write_all(&[0])?;
            w.write_all(&(*idx as u32).to_le_bytes())?;
        }
        OpCode::Nil => w.write_all(&[1])?,
        OpCode::True => w.write_all(&[2])?,
        OpCode::False => w.write_all(&[3])?,
        OpCode::Pop => w.write_all(&[4])?,
        OpCode::Dup => w.write_all(&[5])?,
        OpCode::Swap => w.write_all(&[6])?,
        OpCode::GetLocal(slot) => {
            w.write_all(&[7])?;
            w.write_all(&(*slot as u32).to_le_bytes())?;
        }
        OpCode::SetLocal(slot) => {
            w.write_all(&[8])?;
            w.write_all(&(*slot as u32).to_le_bytes())?;
        }
        OpCode::DefineGlobal(idx) => {
            w.write_all(&[9])?;
            w.write_all(&(*idx as u32).to_le_bytes())?;
        }
        OpCode::GetGlobal(idx) => {
            w.write_all(&[10])?;
            w.write_all(&(*idx as u32).to_le_bytes())?;
        }
        OpCode::SetGlobal(idx) => {
            w.write_all(&[11])?;
            w.write_all(&(*idx as u32).to_le_bytes())?;
        }
        OpCode::Add => w.write_all(&[12])?,
        OpCode::Sub => w.write_all(&[13])?,
        OpCode::Mul => w.write_all(&[14])?,
        OpCode::Div => w.write_all(&[15])?,
        OpCode::Mod => w.write_all(&[16])?,
        OpCode::Neg => w.write_all(&[17])?,
        OpCode::BitAnd => w.write_all(&[18])?,
        OpCode::BitOr => w.write_all(&[19])?,
        OpCode::BitXor => w.write_all(&[20])?,
        OpCode::BitNot => w.write_all(&[21])?,
        OpCode::Shl => w.write_all(&[22])?,
        OpCode::Shr => w.write_all(&[23])?,
        OpCode::Not => w.write_all(&[24])?,
        OpCode::Equal => w.write_all(&[25])?,
        OpCode::NotEqual => w.write_all(&[26])?,
        OpCode::Greater => w.write_all(&[27])?,
        OpCode::GreaterEqual => w.write_all(&[28])?,
        OpCode::Less => w.write_all(&[29])?,
        OpCode::LessEqual => w.write_all(&[30])?,
        OpCode::Jump(target) => {
            w.write_all(&[31])?;
            w.write_all(&(*target as u32).to_le_bytes())?;
        }
        OpCode::JumpIfFalse(target) => {
            w.write_all(&[32])?;
            w.write_all(&(*target as u32).to_le_bytes())?;
        }
        OpCode::JumpIfTrue(target) => {
            w.write_all(&[33])?;
            w.write_all(&(*target as u32).to_le_bytes())?;
        }
        OpCode::Loop(target) => {
            w.write_all(&[34])?;
            w.write_all(&(*target as u32).to_le_bytes())?;
        }
        OpCode::Call(arity) => {
            w.write_all(&[35])?;
            w.write_all(&(*arity as u32).to_le_bytes())?;
        }
        OpCode::Return => w.write_all(&[36])?,
        OpCode::MakeArray(count) => {
            w.write_all(&[37])?;
            w.write_all(&(*count as u32).to_le_bytes())?;
        }
        OpCode::GetIndex => w.write_all(&[38])?,
        OpCode::SetIndex => w.write_all(&[39])?,
        OpCode::MakeStruct {
            name_idx,
            field_count,
        } => {
            w.write_all(&[40])?;
            w.write_all(&(*name_idx as u32).to_le_bytes())?;
            w.write_all(&(*field_count as u32).to_le_bytes())?;
        }
        OpCode::GetField(idx) => {
            w.write_all(&[41])?;
            w.write_all(&(*idx as u32).to_le_bytes())?;
        }
        OpCode::SetField(idx) => {
            w.write_all(&[42])?;
            w.write_all(&(*idx as u32).to_le_bytes())?;
        }
        OpCode::Alloc => w.write_all(&[43])?,
        OpCode::Free => w.write_all(&[44])?,
        OpCode::LoadDeref => w.write_all(&[45])?,
        OpCode::StoreDeref => w.write_all(&[46])?,
        OpCode::Load8 => w.write_all(&[47])?,
        OpCode::Store8 => w.write_all(&[48])?,
        OpCode::AddressOf => w.write_all(&[51])?,
        OpCode::Pow => w.write_all(&[52])?,
        OpCode::JumpIfNotNil(target) => {
            w.write_all(&[53])?;
            w.write_all(&(*target as u32).to_le_bytes())?;
        }
        OpCode::Cast(kind) => {
            w.write_all(&[54])?;
            w.write_all(&[kind.to_u8()])?;
        }
        OpCode::InvokeMethod { name_idx, arity } => {
            w.write_all(&[55])?;
            w.write_all(&(*name_idx as u32).to_le_bytes())?;
            w.write_all(&(*arity as u32).to_le_bytes())?;
        }
        OpCode::Print(arity) => {
            w.write_all(&[49])?;
            w.write_all(&(*arity as u32).to_le_bytes())?;
        }
        OpCode::Println(arity) => {
            w.write_all(&[50])?;
            w.write_all(&(*arity as u32).to_le_bytes())?;
        }
    }
    Ok(())
}

fn read_opcode(r: &mut &[u8]) -> io::Result<OpCode> {
    let mut tag = [0u8; 1];
    r.read_exact(&mut tag)?;
    match tag[0] {
        0 => Ok(OpCode::Constant(read_u32(r)? as usize)),
        1 => Ok(OpCode::Nil),
        2 => Ok(OpCode::True),
        3 => Ok(OpCode::False),
        4 => Ok(OpCode::Pop),
        5 => Ok(OpCode::Dup),
        6 => Ok(OpCode::Swap),
        7 => Ok(OpCode::GetLocal(read_u32(r)? as usize)),
        8 => Ok(OpCode::SetLocal(read_u32(r)? as usize)),
        9 => Ok(OpCode::DefineGlobal(read_u32(r)? as usize)),
        10 => Ok(OpCode::GetGlobal(read_u32(r)? as usize)),
        11 => Ok(OpCode::SetGlobal(read_u32(r)? as usize)),
        12 => Ok(OpCode::Add),
        13 => Ok(OpCode::Sub),
        14 => Ok(OpCode::Mul),
        15 => Ok(OpCode::Div),
        16 => Ok(OpCode::Mod),
        17 => Ok(OpCode::Neg),
        18 => Ok(OpCode::BitAnd),
        19 => Ok(OpCode::BitOr),
        20 => Ok(OpCode::BitXor),
        21 => Ok(OpCode::BitNot),
        22 => Ok(OpCode::Shl),
        23 => Ok(OpCode::Shr),
        24 => Ok(OpCode::Not),
        25 => Ok(OpCode::Equal),
        26 => Ok(OpCode::NotEqual),
        27 => Ok(OpCode::Greater),
        28 => Ok(OpCode::GreaterEqual),
        29 => Ok(OpCode::Less),
        30 => Ok(OpCode::LessEqual),
        31 => Ok(OpCode::Jump(read_u32(r)? as usize)),
        32 => Ok(OpCode::JumpIfFalse(read_u32(r)? as usize)),
        33 => Ok(OpCode::JumpIfTrue(read_u32(r)? as usize)),
        34 => Ok(OpCode::Loop(read_u32(r)? as usize)),
        35 => Ok(OpCode::Call(read_u32(r)? as usize)),
        36 => Ok(OpCode::Return),
        37 => Ok(OpCode::MakeArray(read_u32(r)? as usize)),
        38 => Ok(OpCode::GetIndex),
        39 => Ok(OpCode::SetIndex),
        40 => {
            let name_idx = read_u32(r)? as usize;
            let field_count = read_u32(r)? as usize;
            Ok(OpCode::MakeStruct {
                name_idx,
                field_count,
            })
        }
        41 => Ok(OpCode::GetField(read_u32(r)? as usize)),
        42 => Ok(OpCode::SetField(read_u32(r)? as usize)),
        43 => Ok(OpCode::Alloc),
        44 => Ok(OpCode::Free),
        45 => Ok(OpCode::LoadDeref),
        46 => Ok(OpCode::StoreDeref),
        47 => Ok(OpCode::Load8),
        48 => Ok(OpCode::Store8),
        49 => Ok(OpCode::Print(read_u32(r)? as usize)),
        50 => Ok(OpCode::Println(read_u32(r)? as usize)),
        51 => Ok(OpCode::AddressOf),
        52 => Ok(OpCode::Pow),
        53 => Ok(OpCode::JumpIfNotNil(read_u32(r)? as usize)),
        54 => {
            let mut kind = [0u8; 1];
            r.read_exact(&mut kind)?;
            let kind = CastKind::from_u8(kind[0]).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "Unknown CastKind tag")
            })?;
            Ok(OpCode::Cast(kind))
        }
        55 => {
            let name_idx = read_u32(r)? as usize;
            let arity = read_u32(r)? as usize;
            Ok(OpCode::InvokeMethod { name_idx, arity })
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unknown OpCode tag in bytecode stream",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bytecode_roundtrip() {
        let mut chunk = Chunk::new();
        let c1 = chunk.add_constant(Value::Int(42));
        let c2 = chunk.add_constant(Value::from("hello"));
        chunk.write_opcode(OpCode::Constant(c1), 1);
        chunk.write_opcode(OpCode::Constant(c2), 1);
        chunk.write_opcode(OpCode::Add, 2);
        chunk.write_opcode(OpCode::AddressOf, 3);
        chunk.write_opcode(OpCode::Load8, 3);
        chunk.write_opcode(OpCode::Store8, 3);
        chunk.write_opcode(OpCode::Pow, 3);
        chunk.write_opcode(OpCode::JumpIfNotNil(9), 3);
        chunk.write_opcode(OpCode::Cast(CastKind::Float), 3);
        chunk.write_opcode(OpCode::Println(1), 3);
        chunk.write_opcode(OpCode::Return, 2);

        let func = CompiledFunction {
            name: "test_fn".into(),
            arity: 1,
            chunk,
            is_unsafe: false,
        };

        let bytes = serialize_function(&func).unwrap();
        let decoded = deserialize_function(&bytes).unwrap();

        assert_eq!(func.name, decoded.name);
        assert_eq!(func.arity, decoded.arity);
        assert_eq!(func.chunk.code, decoded.chunk.code);
        assert_eq!(func.chunk.constants, decoded.chunk.constants);
        assert_eq!(func.chunk.lines, decoded.chunk.lines);
    }
}
