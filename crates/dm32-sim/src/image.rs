//! The synthetic codeplug image shared with the Node regen script.

/// xorshift32 from `seed`; each byte is the low 8 bits of the state after a step.
pub fn synthetic_image(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x & 0xFF) as u8
        })
        .collect()
}
