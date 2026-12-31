//! SHA-256 (FIPS 180-4), which tells the texts of compiled chunks apart. Whoever gives a text picks its bytes, so a hash
//! that two texts can be made to share would run one of them as the code compiled from the other.

/// The digest of a text, as the words of the standard.
pub type Digest = [u32; 8];

/// The bytes one round of compression takes.
const BLOCK: usize = 64;
/// The bytes at the end of the last block that say how many bits the text has.
const LENGTH: usize = size_of::<u64>();

const INITIAL: Digest = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

#[rustfmt::skip]
const ROUNDS: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4, 0xab1c_5ed5,
    0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe, 0x9bdc_06a7, 0xc19b_f174,
    0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f, 0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da,
    0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7, 0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967,
    0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc, 0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85,
    0xa2bf_e8a1, 0xa81a_664b, 0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070,
    0x19a4_c116, 0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7, 0xc671_78f2,
];

/// The SHA-256 digest of a text.
#[must_use]
pub fn sha256(text: &[u8]) -> Digest {
    let mut state = INITIAL;
    let (blocks, rest) = text.as_chunks::<BLOCK>();
    for block in blocks {
        compress(&mut state, block);
    }
    // A one bit ends the text, and its length in bits the last block: a second one if there is no room for both.
    let mut last = [[0; BLOCK]; 2];
    let tail = last.as_flattened_mut();
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 0x80;
    let end = match rest.len() + 1 + LENGTH <= BLOCK {
        true => BLOCK,
        false => 2 * BLOCK,
    };
    let bits = u64::try_from(text.len())
        .ok()
        .and_then(|n| n.checked_mul(8));
    let bits = bits.expect("the length of a text in bits fits in 64 of them");
    tail[end - LENGTH..end].copy_from_slice(&bits.to_be_bytes());
    for block in &last[..end / BLOCK] {
        compress(&mut state, block);
    }
    state
}

fn compress(state: &mut Digest, block: &[u8; BLOCK]) {
    let (words, _) = block.as_chunks::<4>();
    let mut schedule = [0; ROUNDS.len()];
    for (word, bytes) in schedule.iter_mut().zip(words) {
        *word = u32::from_be_bytes(*bytes);
    }
    for i in words.len()..schedule.len() {
        let (near, far) = (schedule[i - 15], schedule[i - 2]);
        let near = near.rotate_right(7) ^ near.rotate_right(18) ^ (near >> 3);
        let far = far.rotate_right(17) ^ far.rotate_right(19) ^ (far >> 10);
        schedule[i] = schedule[i - 16]
            .wrapping_add(near)
            .wrapping_add(schedule[i - 7])
            .wrapping_add(far);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for (word, round) in schedule.iter().zip(&ROUNDS) {
        let choice = (e & f) ^ (!e & g);
        let majority = (a & b) ^ (a & c) ^ (b & c);
        let first = h
            .wrapping_add(e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25))
            .wrapping_add(choice)
            .wrapping_add(*round)
            .wrapping_add(*word);
        let second =
            (a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22)).wrapping_add(majority);
        (h, g, f, e) = (g, f, e, d.wrapping_add(first));
        (d, c, b, a) = (c, b, a, first.wrapping_add(second));
    }
    for (word, mixed) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *word = word.wrapping_add(mixed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[rustfmt::skip]
    fn the_examples_of_the_standard_have_the_digests_it_lists() {
        let of_no_block = b"";
        let of_one = b"abc";
        let of_448_bits = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        let of_896_bits = b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmno\
                            ijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu";
        assert_eq!(sha256(of_no_block), [0xe3b0_c442, 0x98fc_1c14, 0x9afb_f4c8, 0x996f_b924, 0x27ae_41e4, 0x649b_934c, 0xa495_991b, 0x7852_b855]);
        assert_eq!(sha256(of_one), [0xba78_16bf, 0x8f01_cfea, 0x4141_40de, 0x5dae_2223, 0xb003_61a3, 0x9617_7a9c, 0xb410_ff61, 0xf200_15ad]);
        assert_eq!(sha256(of_448_bits), [0x248d_6a61, 0xd206_38b8, 0xe5c0_2693, 0x0c3e_6039, 0xa33c_e459, 0x64ff_2167, 0xf6ec_edd4, 0x19db_06c1]);
        assert_eq!(sha256(of_896_bits), [0xcf5b_16a7, 0x78af_8380, 0x036c_e59e, 0x7b04_9237, 0x0b24_9b11, 0xe8f0_7a51, 0xafac_4503, 0x7afe_e9d1]);
        assert_eq!(sha256(&[b'a'; 1_000_000]), [0xcdc7_6e5c, 0x9914_fb92, 0x81a1_c7e2, 0x84d7_3e67, 0xf180_9a48, 0xa497_200e, 0x046d_39cc, 0xc711_2cd0]);
    }

    /// The text that repeats the bytes from 0 to 250.
    fn counting(length: usize) -> Vec<u8> {
        (0..=250).cycle().take(length).collect()
    }

    #[test]
    #[rustfmt::skip]
    fn texts_of_every_length_around_the_ends_of_blocks_have_the_digests_others_give_them() {
        let digests: Vec<u8> = (0..=200)
            .flat_map(|length| sha256(&counting(length)))
            .flat_map(u32::to_be_bytes)
            .collect();
        assert_eq!(sha256(&digests), [0x64ef_7c22, 0x9fce_2408, 0xb533_6b6a, 0x542f_ea0e, 0x078c_3a87, 0xd2da_85cb, 0x3fc5_2e20, 0x08b6_5021]);
    }

    #[test]
    fn a_text_that_differs_in_one_byte_or_in_its_length_has_another_digest() {
        let text = counting(130);
        let digest = sha256(&text);
        for at in 0..text.len() {
            let mut other = text.clone();
            other[at] ^= 1;
            assert_ne!(sha256(&other), digest, "byte {at}");
            assert_ne!(sha256(&text[..at]), digest, "the first {at} bytes");
        }
        // What fills up the last block is no part of the text.
        assert_ne!(sha256(b"abc\x80"), sha256(b"abc"));
        assert_ne!(sha256(b"abc\0"), sha256(b"abc"));
    }
}
