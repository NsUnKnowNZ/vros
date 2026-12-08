//! `random_get` (ARCHITECTURE.md §6.2).

use crate::{Outcome, ok_or};
use vros_rt::{Error, RANDOM_MAX, nr, println, sys};

/// Two reads differ, a large read has about as many one bits as zero bits,
/// and the call checks its buffer.
pub fn random_bytes(_: &mut crate::Ctx) -> Outcome {
    let (mut a, mut b) = ([0u8; 64], [0u8; 64]);
    ok_or(sys::random_get(&mut a), "random_get failed")?;
    ok_or(sys::random_get(&mut b), "random_get failed")?;
    if a == b || a == [0; 64] {
        return Err("two random reads were equal (or zero)");
    }
    // 64 KiB: 524,288 bits. A fair source gives half ones, give or take
    // ~360 (one standard deviation); 1% off is 14 deviations.
    let mut page = [0u8; 4096];
    let mut ones = 0u64;
    for _ in 0..16 {
        ok_or(sys::random_get(&mut page), "random_get of 4 KiB failed")?;
        ones += page.iter().map(|b| u64::from(b.count_ones())).sum::<u64>();
    }
    let half = 65536 * 4;
    println!("measure: user::random_ones_in_64kib {ones} of {}", 2 * half);
    if ones.abs_diff(half) > half / 100 {
        return Err("random bytes are far from half ones");
    }
    // Bad buffers are refused.
    if vros_rt::raw_call(nr::RANDOM_GET, [0x10, 16, 0, 0, 0]) != Err(Error::BadAddress) {
        return Err("random_get into an unmapped address was not refused");
    }
    if vros_rt::raw_call(
        nr::RANDOM_GET,
        [page.as_mut_ptr() as usize, RANDOM_MAX + 1, 0, 0, 0],
    ) != Err(Error::InvalidArgument)
    {
        return Err("random_get of more than RANDOM_MAX bytes was not refused");
    }
    Ok(())
}
