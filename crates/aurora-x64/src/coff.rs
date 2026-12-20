//! Windows x64 COFF object writer for the x86-64 backend.
//!
//! The writer serialises the [`ObjectArtifact`] produced by the backend's own
//! instruction encoder into a relocatable `IMAGE_FILE_MACHINE_AMD64` object
//! with `.text` and optional `.rdata` sections. It needs no external assembler.

use crate::encoder::{ObjectArtifact, RelocKind, SectionId};
use crate::X64Error;
use std::collections::BTreeMap;

const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const IMAGE_SCN_CNT_CODE: u32 = 0x0000_0020;
const IMAGE_SCN_CNT_INITIALIZED_DATA: u32 = 0x0000_0040;
const IMAGE_SCN_ALIGN_4BYTES: u32 = 0x0030_0000;
const IMAGE_SCN_ALIGN_16BYTES: u32 = 0x0050_0000;
const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
const IMAGE_REL_AMD64_REL32: u16 = 0x0004;
const IMAGE_SYM_CLASS_EXTERNAL: u8 = 2;
const IMAGE_SYM_CLASS_STATIC: u8 = 3;
const IMAGE_SYM_DTYPE_FUNCTION: u16 = 0x20;

fn push_u16(buffer: &mut Vec<u8>, value: u16) {
    buffer.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(buffer: &mut Vec<u8>, value: u32) {
    buffer.extend_from_slice(&value.to_le_bytes());
}

fn push_i16(buffer: &mut Vec<u8>, value: i16) {
    buffer.extend_from_slice(&value.to_le_bytes());
}

fn section_number(section: Option<SectionId>) -> i16 {
    match section {
        Some(SectionId::Text) => 1,
        Some(SectionId::RData) => 2,
        None => 0,
    }
}

/// Serialises an [`ObjectArtifact`] into Windows x64 COFF object bytes.
pub(crate) fn write_coff(object: &ObjectArtifact) -> Result<Vec<u8>, X64Error> {
    let include_rdata = !object.rdata.is_empty();
    let section_count: u16 = if include_rdata { 2 } else { 1 };

    let mut string_table = Vec::new();
    string_table.extend_from_slice(&[0u8; 4]);
    let mut long_name_offsets: BTreeMap<String, u32> = BTreeMap::new();
    for symbol in &object.symbols {
        if symbol.name.len() > 8 && !long_name_offsets.contains_key(&symbol.name) {
            let offset = u32::try_from(string_table.len())
                .map_err(|_| X64Error::Encoding("COFF string table exceeds 4 GiB".to_string()))?;
            long_name_offsets.insert(symbol.name.clone(), offset);
            string_table.extend_from_slice(symbol.name.as_bytes());
            string_table.push(0);
        }
    }
    let string_table_length = u32::try_from(string_table.len())
        .map_err(|_| X64Error::Encoding("COFF string table exceeds 4 GiB".to_string()))?;
    string_table[..4].copy_from_slice(&string_table_length.to_le_bytes());

    let mut symbol_indices: BTreeMap<&str, u32> = BTreeMap::new();
    for (index, symbol) in object.symbols.iter().enumerate() {
        symbol_indices.insert(symbol.name.as_str(), index as u32);
    }
    for relocation in &object.relocations {
        if !symbol_indices.contains_key(relocation.symbol.as_str()) {
            return Err(X64Error::Encoding(format!(
                "relocation references unknown symbol `{}`",
                relocation.symbol
            )));
        }
        if relocation.kind != RelocKind::Rel32 {
            return Err(X64Error::Encoding(
                "unsupported COFF relocation kind".to_string(),
            ));
        }
    }

    let text_relocations: Vec<_> = object
        .relocations
        .iter()
        .filter(|relocation| relocation.section == SectionId::Text)
        .collect();
    let rdata_relocations: Vec<_> = object
        .relocations
        .iter()
        .filter(|relocation| relocation.section == SectionId::RData)
        .collect();
    if !rdata_relocations.is_empty() {
        return Err(X64Error::Encoding(
            "data-section relocations are not supported".to_string(),
        ));
    }

    let header_size = 20u32;
    let section_headers_size = u32::from(section_count) * 40;
    let mut offset = header_size + section_headers_size;

    let text_data_size = u32::try_from(object.text.len())
        .map_err(|_| X64Error::Encoding("text section exceeds 4 GiB".to_string()))?;
    let text_data_pointer = offset;
    offset += text_data_size;
    let text_reloc_pointer = if text_relocations.is_empty() {
        0
    } else {
        let pointer = offset;
        offset += u32::try_from(text_relocations.len())
            .ok()
            .and_then(|count| count.checked_mul(10))
            .ok_or_else(|| X64Error::Encoding("relocation table exceeds 4 GiB".to_string()))?;
        pointer
    };
    let text_reloc_count = u16::try_from(text_relocations.len())
        .map_err(|_| X64Error::Encoding("too many relocations in .text".to_string()))?;

    let mut rdata_data_pointer = 0u32;
    let rdata_data_size = if include_rdata {
        let size = u32::try_from(object.rdata.len())
            .map_err(|_| X64Error::Encoding("rdata section exceeds 4 GiB".to_string()))?;
        rdata_data_pointer = offset;
        offset += size;
        size
    } else {
        0
    };

    let symbol_table_pointer = offset;
    let symbol_count = u32::try_from(object.symbols.len())
        .map_err(|_| X64Error::Encoding("too many COFF symbols".to_string()))?;
    offset = offset
        .checked_add(
            symbol_count
                .checked_mul(18)
                .ok_or_else(|| X64Error::Encoding("symbol table too large".to_string()))?,
        )
        .ok_or_else(|| X64Error::Encoding("COFF object too large".to_string()))?;
    let _ = offset;

    let mut file = Vec::new();
    // IMAGE_FILE_HEADER
    push_u16(&mut file, IMAGE_FILE_MACHINE_AMD64);
    push_u16(&mut file, section_count);
    push_u32(&mut file, 0); // TimeDateStamp
    push_u32(&mut file, symbol_table_pointer);
    push_u32(&mut file, symbol_count);
    push_u16(&mut file, 0); // SizeOfOptionalHeader
    push_u16(&mut file, 0); // Characteristics

    // Section header: .text
    file.extend_from_slice(&[b'.', b't', b'e', b'x', b't', 0, 0, 0]);
    push_u32(&mut file, 0); // VirtualSize
    push_u32(&mut file, 0); // VirtualAddress
    push_u32(&mut file, text_data_size);
    push_u32(&mut file, text_data_pointer);
    push_u32(&mut file, text_reloc_pointer);
    push_u32(&mut file, 0); // PointerToLinenumbers
    push_u16(&mut file, text_reloc_count);
    push_u16(&mut file, 0); // NumberOfLinenumbers
    push_u32(
        &mut file,
        IMAGE_SCN_CNT_CODE | IMAGE_SCN_MEM_EXECUTE | IMAGE_SCN_MEM_READ | IMAGE_SCN_ALIGN_16BYTES,
    );

    if include_rdata {
        file.extend_from_slice(&[b'.', b'r', b'd', b'a', b't', b'a', 0, 0]);
        push_u32(&mut file, 0); // VirtualSize
        push_u32(&mut file, 0); // VirtualAddress
        push_u32(&mut file, rdata_data_size);
        push_u32(&mut file, rdata_data_pointer);
        push_u32(&mut file, 0); // PointerToRelocations
        push_u32(&mut file, 0); // PointerToLinenumbers
        push_u16(&mut file, 0); // NumberOfRelocations
        push_u16(&mut file, 0); // NumberOfLinenumbers
        push_u32(
            &mut file,
            IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ | IMAGE_SCN_ALIGN_4BYTES,
        );
    }

    debug_assert_eq!(file.len() as u32, text_data_pointer);
    file.extend_from_slice(&object.text);
    for relocation in &text_relocations {
        push_u32(&mut file, relocation.offset);
        push_u32(
            &mut file,
            *symbol_indices
                .get(relocation.symbol.as_str())
                .expect("validated above"),
        );
        push_u16(&mut file, IMAGE_REL_AMD64_REL32);
    }
    if include_rdata {
        debug_assert_eq!(file.len() as u32, rdata_data_pointer);
        file.extend_from_slice(&object.rdata);
    }
    debug_assert_eq!(file.len() as u32, symbol_table_pointer);

    for symbol in &object.symbols {
        if symbol.name.len() <= 8 {
            let mut name = [0u8; 8];
            name[..symbol.name.len()].copy_from_slice(symbol.name.as_bytes());
            file.extend_from_slice(&name);
        } else {
            push_u32(&mut file, 0);
            push_u32(
                &mut file,
                *long_name_offsets
                    .get(&symbol.name)
                    .expect("long name offset recorded"),
            );
        }
        push_u32(&mut file, symbol.offset);
        push_i16(&mut file, section_number(symbol.section));
        let symbol_type = if symbol.is_function {
            IMAGE_SYM_DTYPE_FUNCTION
        } else {
            0
        };
        push_u16(&mut file, symbol_type);
        let storage_class = if symbol.is_global {
            IMAGE_SYM_CLASS_EXTERNAL
        } else {
            IMAGE_SYM_CLASS_STATIC
        };
        file.push(storage_class);
        file.push(0); // NumberOfAuxSymbols
    }

    file.extend_from_slice(&string_table);
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::{Relocation, SectionId, SymbolDef};

    fn sample_artifact() -> ObjectArtifact {
        ObjectArtifact {
            text: vec![0xE8, 0, 0, 0, 0, 0xC3],
            rdata: vec![b'h', b'i', 0],
            relocations: vec![Relocation {
                section: SectionId::Text,
                offset: 1,
                symbol: "av_print".to_string(),
                kind: RelocKind::Rel32,
            }],
            symbols: vec![
                SymbolDef {
                    name: "main".to_string(),
                    section: Some(SectionId::Text),
                    offset: 0,
                    is_global: true,
                    is_function: true,
                },
                SymbolDef {
                    name: ".Lstr.0".to_string(),
                    section: Some(SectionId::RData),
                    offset: 0,
                    is_global: false,
                    is_function: false,
                },
                SymbolDef {
                    name: "av_print".to_string(),
                    section: None,
                    offset: 0,
                    is_global: true,
                    is_function: true,
                },
            ],
        }
    }

    #[test]
    fn writes_amd64_coff_header_and_sections() {
        let bytes = write_coff(&sample_artifact()).unwrap();
        assert_eq!(&bytes[0..2], &[0x64, 0x86]);
        assert_eq!(u16::from_le_bytes([bytes[2], bytes[3]]), 2);
        let symbol_table_pointer = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let symbol_count = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        assert_eq!(symbol_count, 3);
        assert_eq!(&bytes[20..25], b".text");
        assert_eq!(&bytes[60..66], b".rdata");

        let text_pointer = u32::from_le_bytes([
            bytes[20 + 20],
            bytes[21 + 20],
            bytes[22 + 20],
            bytes[23 + 20],
        ]) as usize;
        let text_size = u32::from_le_bytes([
            bytes[20 + 16],
            bytes[21 + 16],
            bytes[22 + 16],
            bytes[23 + 16],
        ]) as usize;
        assert_eq!(
            &bytes[text_pointer..text_pointer + text_size],
            &[0xE8, 0, 0, 0, 0, 0xC3]
        );

        // Symbol table starts where expected and string table length includes itself.
        assert_eq!(symbol_table_pointer as usize + 3 * 18, bytes.len() - 4);
        let string_table_len = u32::from_le_bytes([
            bytes[bytes.len() - 4],
            bytes[bytes.len() - 3],
            bytes[bytes.len() - 2],
            bytes[bytes.len() - 1],
        ]);
        assert_eq!(string_table_len as usize, 4);
    }

    #[test]
    fn writes_long_symbol_names_into_string_table() {
        let mut artifact = sample_artifact();
        artifact.symbols[2].name = "av_print_newline".to_string();
        artifact.relocations[0].symbol = "av_print_newline".to_string();
        let bytes = write_coff(&artifact).unwrap();
        assert!(bytes
            .windows(16)
            .any(|window| window == b"av_print_newline"));
    }
}
