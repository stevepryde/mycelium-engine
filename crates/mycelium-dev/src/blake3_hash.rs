//! Pure-Rust standard BLAKE3 256-bit cryptographic hash (`PROJ-6`).

const IV: [u32; 8] = [
    0x6A09_E667,
    0xBB67_AE85,
    0x3C6E_F372,
    0xA54F_F53A,
    0x510E_527F,
    0x9B05_688C,
    0x1F83_D9AB,
    0x5BE0_CD19,
];

const MSG_PERMUTATION: [usize; 16] = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];

const BLOCK_LEN: usize = 64;
const CHUNK_LEN: usize = 1024;

const CHUNK_START: u32 = 1 << 0;
const CHUNK_END: u32 = 1 << 1;
const PARENT: u32 = 1 << 2;
const ROOT: u32 = 1 << 3;

#[inline]
fn g(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, mx: u32, my: u32) {
    state[a] = state[a].wrapping_add(state[b]).wrapping_add(mx);
    state[d] = (state[d] ^ state[a]).rotate_right(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(12);
    state[a] = state[a].wrapping_add(state[b]).wrapping_add(my);
    state[d] = (state[d] ^ state[a]).rotate_right(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(7);
}

fn round(state: &mut [u32; 16], m: &[u32; 16]) {
    g(state, 0, 4, 8, 12, m[0], m[1]);
    g(state, 1, 5, 9, 13, m[2], m[3]);
    g(state, 2, 6, 10, 14, m[4], m[5]);
    g(state, 3, 7, 11, 15, m[6], m[7]);
    g(state, 0, 5, 10, 15, m[8], m[9]);
    g(state, 1, 6, 11, 12, m[10], m[11]);
    g(state, 2, 7, 8, 13, m[12], m[13]);
    g(state, 3, 4, 9, 14, m[14], m[15]);
}

fn permute(m: &mut [u32; 16]) {
    let mut permuted = [0u32; 16];
    for i in 0..16 {
        permuted[i] = m[MSG_PERMUTATION[i]];
    }
    *m = permuted;
}

fn words_from_le_bytes(bytes: &[u8; 64]) -> [u32; 16] {
    let mut out = [0u32; 16];
    let (chunks, _) = bytes.as_chunks::<4>();
    for (i, chunk) in chunks.iter().enumerate() {
        out[i] = u32::from_le_bytes(*chunk);
    }
    out
}

fn compress(
    chaining_value: &[u32; 8],
    block_words: &[u32; 16],
    counter: u64,
    block_len: u32,
    flags: u32,
) -> [u32; 16] {
    let mut state = [
        chaining_value[0],
        chaining_value[1],
        chaining_value[2],
        chaining_value[3],
        chaining_value[4],
        chaining_value[5],
        chaining_value[6],
        chaining_value[7],
        IV[0],
        IV[1],
        IV[2],
        IV[3],
        counter as u32,
        (counter >> 32) as u32,
        block_len,
        flags,
    ];
    let mut m = *block_words;
    for r in 0..7 {
        round(&mut state, &m);
        if r < 6 {
            permute(&mut m);
        }
    }
    for i in 0..8 {
        state[i] ^= state[i + 8];
        state[i + 8] ^= chaining_value[i];
    }
    state
}

#[inline]
fn first_8_words(out: [u32; 16]) -> [u32; 8] {
    [
        out[0], out[1], out[2], out[3], out[4], out[5], out[6], out[7],
    ]
}

fn hash_chunk(chunk: &[u8], chunk_counter: u64, is_single_root: bool) -> [u32; 8] {
    let mut cv = IV;
    if chunk.is_empty() {
        let block = [0u32; 16];
        let mut flags = CHUNK_START | CHUNK_END;
        if is_single_root {
            flags |= ROOT;
        }
        return first_8_words(compress(&cv, &block, chunk_counter, 0, flags));
    }
    let blocks = chunk.chunks(BLOCK_LEN).collect::<Vec<_>>();
    let last_idx = blocks.len() - 1;
    for (idx, block_bytes) in blocks.into_iter().enumerate() {
        let mut padded = [0u8; 64];
        padded[..block_bytes.len()].copy_from_slice(block_bytes);
        let words = words_from_le_bytes(&padded);
        let mut flags = 0u32;
        if idx == 0 {
            flags |= CHUNK_START;
        }
        if idx == last_idx {
            flags |= CHUNK_END;
            if is_single_root {
                flags |= ROOT;
            }
        }
        cv = first_8_words(compress(
            &cv,
            &words,
            chunk_counter,
            block_bytes.len() as u32,
            flags,
        ));
    }
    cv
}

fn parent_cv(left: &[u32; 8], right: &[u32; 8], is_root: bool) -> [u32; 8] {
    let mut block = [0u32; 16];
    block[..8].copy_from_slice(left);
    block[8..].copy_from_slice(right);
    let flags = if is_root { PARENT | ROOT } else { PARENT };
    first_8_words(compress(&IV, &block, 0, BLOCK_LEN as u32, flags))
}

/// Compute the 32-byte standard BLAKE3 hash of `input`.
#[must_use]
pub fn blake3_hash(input: &[u8]) -> [u8; 32] {
    if input.len() <= CHUNK_LEN {
        let words = hash_chunk(input, 0, true);
        let mut out = [0u8; 32];
        for (i, word) in words.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
        }
        return out;
    }

    let mut stack: Vec<[u32; 8]> = Vec::new();
    let chunks: Vec<&[u8]> = input.chunks(CHUNK_LEN).collect();
    let last_chunk_idx = chunks.len() - 1;

    for (idx, chunk) in chunks.into_iter().enumerate() {
        let cv = hash_chunk(chunk, idx as u64, false);
        if idx < last_chunk_idx {
            let mut new_cv = cv;
            let mut total_chunks = (idx + 1) as u64;
            while total_chunks & 1 == 0 {
                let left = stack.pop().expect("balanced binary stack");
                new_cv = parent_cv(&left, &new_cv, false);
                total_chunks >>= 1;
            }
            stack.push(new_cv);
        } else {
            let mut new_cv = cv;
            while let Some(left) = stack.pop() {
                let is_root = stack.is_empty();
                new_cv = parent_cv(&left, &new_cv, is_root);
            }
            let mut out = [0u8; 32];
            for (i, word) in new_cv.iter().enumerate() {
                out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
            }
            return out;
        }
    }
    unreachable!("non-empty input always processes last chunk")
}

/// Format a 32-byte digest as lowercase hex.
#[must_use]
pub fn to_hex(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blake3_matches_official_vectors() {
        assert_eq!(
            to_hex(&blake3_hash(b"")),
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
        );
        assert_eq!(
            to_hex(&blake3_hash(b"abc")),
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
        );
        // 1025-byte pattern (i % 251) official BLAKE3 test vector
        let data_1025: Vec<u8> = (0..1025).map(|i| (i % 251) as u8).collect();
        assert_eq!(
            to_hex(&blake3_hash(&data_1025)),
            "d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444"
        );
        // 3072-byte (3 chunks) pattern (i % 251)
        let data_3072: Vec<u8> = (0..3072).map(|i| (i % 251) as u8).collect();
        assert_eq!(
            to_hex(&blake3_hash(&data_3072)),
            "b98cb0ff3623be03326b373de6b9095218513e64f1ee2edd2525c7ad1e5cffd2"
        );
        // 102401-byte (100+ chunks) deep Merkle tree pattern (i % 251)
        let data_large: Vec<u8> = (0..102401).map(|i| (i % 251) as u8).collect();
        assert_eq!(
            to_hex(&blake3_hash(&data_large)),
            "cd6e6909a2c0672dc92e3b29f057547558147345290589966fdd79341d76cd98"
        );
    }
}
