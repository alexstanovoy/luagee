//! Host-supplied hash/random keys and the deterministic `math.random` stream.

/// What an interpreter's randomness comes from: both chosen by the host, as the library takes nothing from the
/// operating system (it runs the same everywhere, wasm included).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keys {
    /// The key of the table hash. It must be secret to the scripts and different for every interpreter (draw it from
    /// the host's entropy): a script that learned it could choose keys that collide. No result depends on it:
    /// output, iteration order, fuel spent and memory counted are the same under every key.
    pub hash: [u64; 2],
    /// The seed of `math.random`'s stream: the same seed and calls give the same numbers.
    pub random: u64,
}

/// The stream `math.random` draws from: xoshiro256** seeded by SplitMix64 from the host's seed.
#[derive(Clone, Debug)]
pub struct Random {
    state: [u64; 4],
}

impl Random {
    #[must_use]
    pub fn new(seed: u64) -> Random {
        let mut random = Random { state: [0; 4] };
        random.seed(seed);
        random
    }

    pub fn seed(&mut self, seed: u64) {
        let mut x = seed;
        for slot in &mut self.state {
            x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = x;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            *slot = z ^ (z >> 31);
        }
    }

    pub fn draw(&mut self) -> u64 {
        let s = &mut self.state;
        let result = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        result
    }
}
