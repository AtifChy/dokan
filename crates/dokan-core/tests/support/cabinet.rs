//! Test-only MSZIP cabinet builder for integration tests without the cab crate.

use flate2::{Compress, Compression, FlushCompress, Status};

const CAB_SIGNATURE: &[u8; 4] = b"MSCF";
const HEADER_SIZE: usize = 36;
const FOLDER_ENTRY_SIZE: usize = 8;
const FILE_ENTRY_SIZE: usize = 16;
const MAX_BLOCK_UNCOMPRESSED: usize = 0x8000;
const MSZIP_SIGNATURE: [u8; 2] = *b"CK";
const COMPRESS_TYPE_MSZIP: u16 = 1;

/// Compute the MS-CAB 32-bit XOR block checksum for a CFDATA payload.
fn cab_checksum(bytes: &[u8]) -> u32 {
    let mut value = 0u32;
    let (chunks, tail) = bytes.as_chunks::<4>();
    for &chunk in chunks {
        value ^= u32::from_le_bytes(chunk);
    }
    let mut remainder = 0u32;
    let mut shift = 0u32;
    for &byte in tail {
        remainder |= u32::from(byte) << shift;
        shift += 8;
    }
    match shift {
        0 => value,
        8 => value ^ remainder,
        16 => value ^ (remainder >> 8) ^ ((remainder & 0xff) << 8),
        24 => value ^ (remainder >> 16) ^ (remainder & 0xff00) ^ ((remainder & 0xff) << 16),
        _ => unreachable!("remainder shift is always a multiple of 8 below 32"),
    }
}

/// Build a single-folder MSZIP cabinet matching the supplied member names and bytes.
pub fn mszip_cabinet(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut payload = Vec::new();
    let mut file_records = Vec::with_capacity(entries.len());
    let mut file_table_size = 0usize;
    for &(name, content) in entries {
        let offset = payload.len();
        payload.extend_from_slice(content);
        file_records.push((name, content.len() as u32, offset as u32));
        file_table_size += FILE_ENTRY_SIZE + name.len() + 1;
    }

    let first_file_offset = HEADER_SIZE + FOLDER_ENTRY_SIZE;
    let first_data_offset = first_file_offset + file_table_size;
    let mut blocks = Vec::new();
    let mut num_blocks = 0u16;
    let mut dictionary = Vec::with_capacity(MAX_BLOCK_UNCOMPRESSED);
    let mut compressor = Compress::new(Compression::best(), false);

    for chunk in payload.chunks(MAX_BLOCK_UNCOMPRESSED) {
        compressor.reset();
        if !dictionary.is_empty() {
            compressor.set_dictionary(&dictionary).unwrap();
        }
        let mut block = Vec::with_capacity(0x10000);
        block.extend_from_slice(&MSZIP_SIGNATURE);
        let status = compressor
            .compress_vec(chunk, &mut block, FlushCompress::Finish)
            .unwrap();
        assert_eq!(status, Status::StreamEnd);
        let checksum = cab_checksum(&block) ^ ((block.len() as u32) | ((chunk.len() as u32) << 16));
        blocks.extend_from_slice(&checksum.to_le_bytes());
        blocks.extend_from_slice(&(block.len() as u16).to_le_bytes());
        blocks.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
        blocks.extend_from_slice(&block);
        num_blocks = num_blocks.checked_add(1).unwrap();

        if chunk.len() >= MAX_BLOCK_UNCOMPRESSED {
            dictionary.clear();
            dictionary.extend_from_slice(&chunk[chunk.len() - MAX_BLOCK_UNCOMPRESSED..]);
        } else {
            let total = dictionary.len() + chunk.len();
            if total > MAX_BLOCK_UNCOMPRESSED {
                dictionary.drain(..total - MAX_BLOCK_UNCOMPRESSED);
            }
            dictionary.extend_from_slice(chunk);
        }
    }

    let total_size = (first_data_offset + blocks.len()) as u32;
    let mut out = Vec::with_capacity(total_size as usize);
    out.extend_from_slice(CAB_SIGNATURE);
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&total_size.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(first_file_offset as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.push(3);
    out.push(1);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());

    out.extend_from_slice(&(first_data_offset as u32).to_le_bytes());
    out.extend_from_slice(&num_blocks.to_le_bytes());
    out.extend_from_slice(&COMPRESS_TYPE_MSZIP.to_le_bytes());

    for (name, size, offset) in file_records {
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.push(0);
    }

    out.extend_from_slice(&blocks);
    out
}
