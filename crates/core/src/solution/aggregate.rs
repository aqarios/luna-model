//! Duplicate rows for [`Solution::aggregate`].
//!
//! Two rows are equal if every value has the same `Display` string. For `f64`
//! this is bit equality, except that all NaNs print `NaN`, so every NaN maps to
//! one bit pattern first. `-0.0` prints `-0` and stays distinct from `0.0`.
//!
//! Binary and spin columns pack into 64 columns per `u64` word: bit `j` is set
//! if column `j` holds 1.0. Each row gets one hash of its words and its other
//! columns, a hash map groups the rows by hash, and rows with equal hashes are
//! compared word by word, so a hash collision costs time but never merges two
//! different rows. A binary or spin column with any other value (e.g., `-0.0`
//! or `0.5` in a binary column) also stays a raw column, since its bit does not
//! tell all its values apart.
//!
//! The compaction copies the kept rows of every vector in place. If no binary
//! or spin column holds another value, it rebuilds these columns from the words
//! of the kept rows instead, which reads 8 bytes per row and 64 columns.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use indexmap::IndexMap;
use lunamodel_error::{LunaModelError, LunaModelResult};

use super::{Column, Solution};

/// Checks that every per-sample vector has one entry per count, then removes
/// the duplicate rows as described in [`Solution::aggregate`].
pub(super) fn aggregate(sol: &mut Solution) -> LunaModelResult<()> {
    if let Err(e) = check_lengths(sol) {
        // Without duplicates, nothing changes, as before the check: e.g., the
        // counts of a solution built column by column may come later.
        return match has_duplicates(sol) {
            Some(false) => Ok(()),
            _ => Err(e),
        };
    }
    // Read on every call, so that an invalid value fails on small inputs too.
    #[cfg(feature = "parallel")]
    let threads = crate::threads::max_threads()?.min(PAR_MAX_THREADS);
    #[cfg(feature = "parallel")]
    if threads > 1 && sol.counts.len().saturating_mul(sol.samples.len()) >= PAR_MIN_VALUES {
        crate::threads::pool(threads)?.install(|| sharded(sol, threads));
        return Ok(());
    }
    serial(sol);
    Ok(())
}

/// Values (rows times columns) from which `aggregate` uses threads. On the
/// Apple M5, 4 threads are faster than one on 22 of 24 inputs from here on
/// (1.61 times as fast in the median), but on only 4 of 11 inputs between
/// 100,000 and 200,000 values.
// shortcut: a compromise for an AMD Threadripper 9960X, where threads win from
// about 100,000 values if the pool is awake, but only from about 500,000 after
// 50 ms idle. Measure again if most callers aggregate in only one of these ways.
#[cfg(feature = "parallel")]
const PAR_MIN_VALUES: usize = 200_000;

/// Most threads that `aggregate` uses.
// shortcut: 4 is the best count on the Apple M5 (4 performance cores) for all
// inputs up to 3,000,000 values, and more threads gain at most 15% above that.
// On an AMD Threadripper 9960X (24 cores), 6 threads take 9% to 19% less time
// above 1,000,000 values, but on the M5 they take 28% to 54% more below
// 3,000,000. Measure a cap per core count if large solutions matter most.
#[cfg(feature = "parallel")]
const PAR_MAX_THREADS: usize = 4;

fn check_lengths(sol: &Solution) -> LunaModelResult<()> {
    let n = sol.counts.len();
    // shortcut: row indices are u32, and u32::MAX marks the end of a chain.
    if n >= NONE as usize {
        return Err(LunaModelError::UnsupportedOperation(
            format!("aggregate supports fewer than {NONE} rows, got {n}").into(),
        ));
    }
    let check = |what: &dyn Fn() -> String, len: usize| match len == n {
        true => Ok(()),
        false => Err(LunaModelError::SampleIncorrectLength(
            format!("{} has {len} entries, expected one per count ({n})", what()).into(),
        )),
    };
    for (name, c) in &sol.samples {
        check(&|| format!("column '{name}'"), c.len())?;
    }
    for (name, v) in &sol.constraints {
        check(&|| format!("constraint '{name}'"), v.len())?;
    }
    for (name, v) in &sol.variable_bounds {
        check(&|| format!("variable bounds of '{name}'"), v.len())?;
    }
    for (name, v) in [
        ("raw_energies", &sol.raw_energies),
        ("obj_values", &sol.obj_values),
    ] {
        if let Some(v) = v {
            check(&|| name.to_string(), v.len())?;
        }
    }
    if let Some(v) = &sol.feasible {
        check(&|| "feasible".to_string(), v.len())?;
    }
    Ok(())
}

/// Whether `sol` has duplicate rows; `None` if its columns differ in length.
fn has_duplicates(sol: &Solution) -> Option<bool> {
    let n = sol.len();
    if n >= NONE as usize || sol.samples.values().any(|c| c.len() != n) {
        return None;
    }
    let (keys, _) = pack(&sol.samples, n);
    let mut h = vec![SEED; n];
    keys.hash(&mut h, 0);
    Some(group(&h, &mut vec![0; n], |a, b| keys.eq(a, b)).len() < n)
}

/// Removes the duplicate rows on the current thread.
fn serial(sol: &mut Solution) {
    let n = sol.counts.len();
    let (keys, exact) = pack(&sol.samples, n);
    let mut h = vec![SEED; n];
    keys.hash(&mut h, 0);
    let kept = group(&h, &mut sol.counts, |a, b| keys.eq(a, b));
    if kept.len() == n {
        return;
    }
    let words = keys.words;
    compact(sol, &kept, exact.then_some(&words[..]));
}

/// Shards of the parallel path: the top bits of the hash of a row pick its shard.
#[cfg(feature = "parallel")]
const SHARDS: usize = 16;

/// A row in the order of its shard: its index and the low half of its hash.
/// Rows that share the low half but differ form a chain, as on a full hash
/// collision.
#[cfg(feature = "parallel")]
type Row = (u32, u32);

/// The distinct rows of one shard, block by block.
#[cfg(feature = "parallel")]
struct Shard {
    /// Row index of each distinct row, in row order.
    kept: Vec<u32>,
    /// The summed counts of each distinct row.
    sums: Vec<usize>,
    /// Where the distinct rows of each block start in `kept`, and the end.
    bounds: Vec<usize>,
}

/// Removes the duplicate rows on the current rayon pool, with up to `blocks`
/// blocks of consecutive rows:
///
/// 1. In parallel over the blocks, each block packs its rows, hashes them and
///    sorts its row indices by shard.
/// 2. In parallel over the shards, each shard groups its rows block by block,
///    so in row order, with its own map. All copies of a row have one hash
///    and so one shard. Consequently, each shard finds the first occurrences
///    and their summed counts exactly, and no merge is needed.
/// 3. In parallel over the blocks, each block collects its kept rows from the
///    shards, writes their counts and rebuilds their binary and spin columns
///    from the words, straight to their final place. Then the other vectors
///    are copied in place, in parallel over the vectors.
///
/// No thread writes memory that another thread reads or writes in the same
/// step. If a binary or spin column holds another value, this runs `serial`.
#[cfg(feature = "parallel")]
fn sharded(sol: &mut Solution, blocks: usize) {
    use rayon::prelude::*;
    let n = sol.counts.len();
    if n == 0 {
        return;
    }
    let len = n.div_ceil(blocks.max(1));
    let nb = n.div_ceil(len);
    // Block b holds rows rb[b]..rb[b + 1].
    let rb: Vec<usize> = (0..=nb).map(|b| (b * len).min(n)).collect();
    // Per block: its rows sorted by shard. Shard j of block b starts at
    // starts[b * (SHARDS + 1) + j] within the block.
    let mut sorted: Vec<Row> = vec![(0, 0); n];
    let mut starts = vec![0u32; nb * (SHARDS + 1)];
    let (raws, bits) = split_cols(&sol.samples);
    let groups: Vec<&[Bit]> = bits.chunks(64).collect();
    let mut words: Vec<Vec<u64>> = groups.iter().map(|_| vec![0u64; n]).collect();
    let parts = split_rows(words.iter_mut().map(|w| &mut w[..]), &rb);
    let out = sorted
        .par_chunks_mut(len)
        .zip(starts.par_chunks_mut(SHARDS + 1));
    let bad = parts
        .into_par_iter()
        .zip(out)
        .enumerate()
        .map(|(b, (mut ws, (out, st)))| {
            let r = rb[b]..rb[b + 1];
            let mut bad = 0;
            for (g, w) in groups.iter().zip(&mut ws) {
                let cols: Vec<Bit> = g.iter().map(|&(c, z)| (&c[r.start..], z)).collect();
                bad |= pack_into(w, &cols);
            }
            let mut h = vec![SEED; r.len()];
            for c in &raws {
                hash_col(&mut h, c[r.clone()].iter().map(|&v| canon(v)));
            }
            for w in &ws {
                hash_col(&mut h, w.iter().copied());
            }
            scatter(&h, r.start, out, st);
            bad
        })
        .reduce(|| 0, |a, b| a | b);
    if bad != 0 {
        // shortcut: a column with other values (e.g., -0.0 or 0.5 in a binary
        // column) costs a second, serial run. Pack in a separate step if it is common.
        return serial(sol);
    }
    let keys = Keys { raws, words };
    let counts = &sol.counts;
    let (sorted, starts, rb) = (&sorted, &starts, &rb);
    // Rows of shard j, block by block.
    let rows = |j: usize| {
        (0..nb).map(move |b| {
            let st = &starts[b * (SHARDS + 1)..];
            &sorted[rb[b] + st[j] as usize..rb[b] + st[j + 1] as usize]
        })
    };
    let shards: Vec<Shard> = (0..SHARDS)
        .into_par_iter()
        .map(|j| {
            let mut g = Groups::default();
            g.head.reserve(rows(j).map(<[Row]>::len).sum());
            let (mut sums, mut bounds) = (Vec::new(), Vec::with_capacity(nb + 1));
            for block in rows(j) {
                bounds.push(g.kept.len());
                for &(r, h) in block {
                    let r = r as usize;
                    // The map takes the tag of an entry from the top bits of its hash.
                    let h = (u64::from(h) << 32) | u64::from(h);
                    match g.find(h, r, |p| keys.eq(p, r)) {
                        Some(k) => sums[k] += counts[r],
                        None => sums.push(counts[r]),
                    }
                }
            }
            bounds.push(g.kept.len());
            Shard {
                kept: g.kept,
                sums,
                bounds,
            }
        })
        .collect();
    let words = keys.words;
    // The kept rows before each block, and their total.
    let mut prefix = vec![0; nb + 1];
    for b in 0..nb {
        let kept: usize = shards
            .iter()
            .map(|sh| sh.bounds[b + 1] - sh.bounds[b])
            .sum();
        prefix[b + 1] = prefix[b] + kept;
    }
    let total = prefix[nb];
    if total == n {
        return;
    }
    // The kept rows of block b in row order, and their counts.
    let block = |b: usize| -> (Vec<u32>, Vec<usize>) {
        let r0 = rb[b];
        let l = rb[b + 1] - r0;
        let (mut mark, mut cnt) = (vec![0u8; l], vec![0usize; l]);
        for sh in &shards {
            for i in sh.bounds[b]..sh.bounds[b + 1] {
                let r = sh.kept[i] as usize - r0;
                mark[r] = 1;
                cnt[r] = sh.sums[i];
            }
        }
        let (mut kb, mut o) = (vec![0u32; l + 1], 0);
        for (i, &m) in mark.iter().enumerate() {
            // No branch: the next row overwrites this one unless it is kept.
            kb[o] = (r0 + i) as u32;
            o += m as usize;
        }
        kb.truncate(o);
        let cb = kb.iter().map(|&r| cnt[r as usize - r0]).collect();
        (kb, cb)
    };
    let Vectors {
        counts,
        mut bits,
        zeros,
        mut floats,
        mut flags,
    } = Vectors::of(sol, true);
    let pc = split_rows(std::iter::once(&mut counts[..]), &prefix);
    let pv = split_rows(bits.iter_mut().map(|v| &mut v[..]), &prefix);
    // No block reads `counts` or a binary or spin column here, so each block
    // writes its kept rows straight to their final place.
    let kept: Vec<Vec<u32>> = pv
        .into_par_iter()
        .zip(pc)
        .enumerate()
        .map(|(b, (mut pv, mut pc))| {
            let (kb, cb) = block(b);
            pc[0].copy_from_slice(&cb);
            unpack(&mut pv, &words, &zeros, &kb);
            kb
        })
        .collect();
    counts.truncate(total);
    for v in bits {
        v.truncate(total);
    }
    let kept = kept.concat();
    if floats.len() + flags.len() > 1 {
        rayon::join(
            || floats.par_iter_mut().for_each(|v| keep_rows(v, &kept)),
            || flags.par_iter_mut().for_each(|v| keep_rows(v, &kept)),
        );
    } else {
        // A parallel region costs more than one vector.
        floats.into_iter().for_each(|v| keep_rows(v, &kept));
        flags.into_iter().for_each(|v| keep_rows(v, &kept));
    }
}

/// The shard of a row hash: its top bits, scaled to `0..SHARDS`.
#[cfg(feature = "parallel")]
#[inline]
fn shard(h: u64) -> usize {
    ((u128::from(h) * SHARDS as u128) >> 64) as usize
}

/// Counting sort of rows `r0..r0 + h.len()` (hashes `h`) by shard: `out`
/// gets the rows of shard 0, then those of shard 1, and so on, each in row
/// order. `starts` (zero on entry) gets where each shard starts, and the end.
#[cfg(feature = "parallel")]
fn scatter(h: &[u64], r0: usize, out: &mut [Row], starts: &mut [u32]) {
    for &x in h {
        starts[shard(x) + 1] += 1;
    }
    for j in 0..SHARDS {
        starts[j + 1] += starts[j];
    }
    let mut pos = starts[..SHARDS].to_vec();
    for (i, &x) in h.iter().enumerate() {
        let p = &mut pos[shard(x)];
        out[*p as usize] = ((r0 + i) as u32, x as u32);
        *p += 1;
    }
}

/// Splits each vector at the offsets `bounds` (from 0 on): per block, its
/// part of every vector.
#[cfg(feature = "parallel")]
fn split_rows<'a, T: 'a>(
    vs: impl Iterator<Item = &'a mut [T]>,
    bounds: &[usize],
) -> Vec<Vec<&'a mut [T]>> {
    let mut parts: Vec<Vec<&mut [T]>> = (1..bounds.len()).map(|_| Vec::new()).collect();
    for mut v in vs {
        for (p, w) in parts.iter_mut().zip(bounds.windows(2)) {
            let (head, tail) = std::mem::take(&mut v).split_at_mut(w[1] - w[0]);
            p.push(head);
            v = tail;
        }
    }
    parts
}

/// The key of every row: the raw columns, and the words of 64 packed binary
/// or spin columns each.
struct Keys<'a> {
    raws: Vec<&'a [f64]>,
    words: Vec<Vec<u64>>,
}

impl Keys<'_> {
    /// Whether rows `a` and `b` have the same key.
    #[inline]
    fn eq(&self, a: usize, b: usize) -> bool {
        self.raws.iter().all(|c| canon(c[a]) == canon(c[b]))
            && self.words.iter().all(|w| w[a] == w[b])
    }

    /// Mixes the key of rows `r0..r0 + h.len()` into `h`.
    fn hash(&self, h: &mut [u64], r0: usize) {
        let r = r0..r0 + h.len();
        for c in &self.raws {
            hash_col(h, c[r.clone()].iter().map(|&v| canon(v)));
        }
        for w in &self.words {
            hash_col(h, w[r.clone()].iter().copied());
        }
    }
}

/// Packs the binary and spin columns, 64 per word. Returns the keys, and
/// whether no binary or spin column holds a value other than its two allowed
/// ones. A column with another value also becomes a raw key column.
fn pack(samples: &IndexMap<String, Column>, n: usize) -> (Keys<'_>, bool) {
    let (mut raws, bits) = split_cols(samples);
    let mut words = Vec::new();
    let mut exact = true;
    for group in bits.chunks(64) {
        let mut w = vec![0u64; n];
        let bad = pack_into(&mut w, group);
        for (j, &(c, _)) in group.iter().enumerate() {
            if bad >> j & 1 == 1 {
                raws.push(c);
            }
        }
        exact &= bad == 0;
        words.push(w);
    }
    (Keys { raws, words }, exact)
}

/// A binary or spin column and the bits of its zero value (0.0 or -1.0).
type Bit<'a> = (&'a [f64], u64);

/// The integer and real columns, and the binary and spin columns with their
/// zero value, in column order.
fn split_cols(samples: &IndexMap<String, Column>) -> (Vec<&[f64]>, Vec<Bit<'_>>) {
    let (mut raws, mut bits) = (Vec::new(), Vec::new());
    for c in samples.values() {
        match c {
            Column::Binary(e) => bits.push((&e.0[..], 0)),
            Column::Spin(e) => bits.push((&e.0[..], NEG_ONE)),
            Column::Integer(e) => raws.push(&e.0[..]),
            Column::Real(e) => raws.push(&e.0[..]),
        }
    }
    (raws, bits)
}

/// Packs up to 64 columns into `word`, from row 0 of each column on. Returns
/// the columns with values other than 1.0 and their zero value, as bits.
fn pack_into(word: &mut [u64], group: &[Bit]) -> u64 {
    let mut bad = 0u64;
    let (octs, rest) = group.as_chunks::<8>();
    for (q, cols) in octs.iter().enumerate() {
        bad |= or_bits::<8>(word, cols, 8 * q as u32);
    }
    let j0 = octs.len() * 8;
    for (k, c) in rest.iter().enumerate() {
        bad |= or_bits::<1>(word, std::slice::from_ref(c), (j0 + k) as u32);
    }
    bad
}

/// ORs the bits of `N` columns into `w` from bit `j` on. Returns the columns
/// with values other than 1.0 and their zero value, as bits from `j` on.
#[inline]
fn or_bits<const N: usize>(w: &mut [u64], cols: &[Bit], j: u32) -> u64 {
    let c: [&[f64]; N] = std::array::from_fn(|k| &cols[k].0[..w.len()]);
    let zero: [u64; N] = std::array::from_fn(|k| cols[k].1);
    let mut bad = 0u64;
    for (r, w) in w.iter_mut().enumerate() {
        let (mut acc, mut inv) = (0u64, 0u64);
        for k in 0..N {
            let b = c[k][r].to_bits();
            acc |= u64::from(b == ONE) << k;
            inv |= u64::from((b != ONE) & (b != zero[k])) << k;
        }
        *w |= acc << j;
        bad |= inv;
    }
    bad << j
}

/// Passes a `u64` through: the row hashes are already mixed.
#[derive(Default)]
struct IdHasher(u64);

impl Hasher for IdHasher {
    fn write(&mut self, _: &[u8]) {
        unreachable!("only u64 keys")
    }

    fn write_u64(&mut self, x: u64) {
        self.0 = x;
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

const SEED: u64 = 0x243F_6A88_85A3_08D3;
const K: u64 = 0x9E37_79B9_7F4A_7C15;
const NONE: u32 = u32::MAX;
const ONE: u64 = 0x3FF0_0000_0000_0000;
const NEG_ONE: u64 = 0xBFF0_0000_0000_0000;

/// The bits of `v`, with every NaN mapped to one pattern: Rust prints all NaNs as `NaN`.
#[inline]
fn canon(v: f64) -> u64 {
    if v.is_nan() {
        f64::NAN.to_bits()
    } else {
        v.to_bits()
    }
}

/// Folded multiply: mixes `w` into `h`.
#[inline]
fn mix(h: u64, w: u64) -> u64 {
    let m = u128::from(h ^ w) * u128::from(K);
    (m as u64) ^ ((m >> 64) as u64)
}

#[inline]
fn hash_col(h: &mut [u64], words: impl Iterator<Item = u64>) {
    for (h, w) in h.iter_mut().zip(words) {
        *h = mix(*h, w);
    }
}

/// Distinct rows found so far, grouped by hash. Rows of one hash that differ
/// form a chain.
#[derive(Default)]
struct Groups {
    head: HashMap<u64, u32, BuildHasherDefault<IdHasher>>,
    /// Row index of each distinct row, in order of first occurrence.
    kept: Vec<u32>,
    /// Per distinct row: the next distinct row with the same hash, or `NONE`.
    chain: Vec<u32>,
}

impl Groups {
    /// Returns `Some(k)` if row `r` (hash `h`) equals the `k`-th distinct row;
    /// otherwise adds `r` as a new distinct row and returns `None`. `eq(p)`
    /// says whether row `r` equals row `p`.
    #[inline]
    fn find(&mut self, h: u64, r: usize, eq: impl Fn(usize) -> bool) -> Option<usize> {
        let next = self.kept.len() as u32;
        let mut k = *self.head.entry(h).or_insert(next);
        if k != next {
            loop {
                if eq(self.kept[k as usize] as usize) {
                    return Some(k as usize);
                }
                match self.chain[k as usize] {
                    NONE => {
                        self.chain[k as usize] = next;
                        break;
                    }
                    c => k = c,
                }
            }
        }
        self.kept.push(r as u32);
        self.chain.push(NONE);
        None
    }
}

/// Groups rows by `h`; `eq(a, b)` compares rows `a` and `b`. Returns the first
/// occurrences in row order and adds the counts of the copies to them.
fn group(h: &[u64], counts: &mut [usize], eq: impl Fn(usize, usize) -> bool) -> Vec<u32> {
    let mut g = Groups::default();
    g.head.reserve(h.len());
    for (r, &h) in h.iter().enumerate() {
        if let Some(k) = g.find(h, r, |p| eq(p, r)) {
            counts[g.kept[k] as usize] += counts[r];
        }
    }
    g.kept
}

/// The per-sample vectors of a solution, split for the compaction.
struct Vectors<'a> {
    counts: &'a mut Vec<usize>,
    /// The binary and spin columns, if they are rebuilt from the words.
    bits: Vec<&'a mut Vec<f64>>,
    /// The bits of the zero value of each column in `bits`.
    zeros: Vec<u64>,
    /// The other `f64` vectors: columns, raw energies, objective values.
    floats: Vec<&'a mut Vec<f64>>,
    /// The `bool` vectors: constraints, variable bounds, feasibility.
    flags: Vec<&'a mut Vec<bool>>,
}

impl<'a> Vectors<'a> {
    /// The vectors of `sol`; with `unpack`, the binary and spin columns go to
    /// `bits`, otherwise to `floats`.
    fn of(sol: &'a mut Solution, unpack: bool) -> Self {
        let (mut bits, mut zeros, mut floats) = (Vec::new(), Vec::new(), Vec::new());
        for c in sol.samples.values_mut() {
            let (data, zero) = match c {
                Column::Binary(e) => (&mut e.0, Some(0)),
                Column::Spin(e) => (&mut e.0, Some(NEG_ONE)),
                Column::Integer(e) => (&mut e.0, None),
                Column::Real(e) => (&mut e.0, None),
            };
            match zero.filter(|_| unpack) {
                Some(z) => {
                    bits.push(data);
                    zeros.push(z);
                }
                None => floats.push(data),
            }
        }
        floats.extend(sol.raw_energies.iter_mut().chain(sol.obj_values.iter_mut()));
        let mut flags: Vec<&mut Vec<bool>> = sol
            .constraints
            .values_mut()
            .chain(sol.variable_bounds.values_mut())
            .collect();
        flags.extend(sol.feasible.as_mut());
        Vectors {
            counts: &mut sol.counts,
            bits,
            zeros,
            floats,
            flags,
        }
    }
}

/// Keeps rows `kept` (increasing) of every per-sample vector, in place. With
/// `words`, the binary and spin columns are rebuilt from them.
fn compact(sol: &mut Solution, kept: &[u32], words: Option<&[Vec<u64>]>) {
    let v = Vectors::of(sol, words.is_some());
    keep_rows(v.counts, kept);
    if let Some(words) = words {
        let mut bits = v.bits;
        let mut heads: Vec<&mut [f64]> = bits.iter_mut().map(|c| &mut c[..]).collect();
        unpack(&mut heads, words, &v.zeros, kept);
        for c in bits {
            c.truncate(kept.len());
        }
    }
    for c in v.floats {
        keep_rows(c, kept);
    }
    for c in v.flags {
        keep_rows(c, kept);
    }
}

/// Writes rows `kept` of the binary and spin columns `cols` (zero values
/// `zeros`) from their word vectors `words`: `cols[j][i]` gets the value of
/// column `j` in row `kept[i]`. Exact if no such column holds another value.
fn unpack(cols: &mut [&mut [f64]], words: &[Vec<u64>], zeros: &[u64], kept: &[u32]) {
    for ((w, cols), zeros) in words.iter().zip(cols.chunks_mut(64)).zip(zeros.chunks(64)) {
        let wk: Vec<u64> = kept.iter().map(|&r| w[r as usize]).collect();
        for (j, (d, &z)) in cols.iter_mut().zip(zeros).enumerate() {
            for (d, &x) in d.iter_mut().zip(&wk) {
                *d = f64::from_bits(if x >> j & 1 == 1 { ONE } else { z });
            }
        }
    }
}

/// `kept` increases, so `kept[i] >= i` and the copy can run in place.
fn keep_rows<T: Copy>(v: &mut Vec<T>, kept: &[u32]) {
    for (i, &k) in kept.iter().enumerate() {
        v[i] = v[k as usize];
    }
    v.truncate(kept.len());
}

#[cfg(test)]
mod tests {
    use super::*;
    use itertools::Itertools;
    use rand::{RngExt, SeedableRng, rngs::StdRng};

    /// The string-key implementation that `aggregate` replaced, as the reference.
    fn reference(sol: &mut Solution) {
        let mut dups: HashMap<String, usize> = HashMap::new();
        let mut to_rm: IndexMap<usize, usize> = IndexMap::new();
        let mut indices: Vec<usize> = Vec::new();

        for sample in sol.samples() {
            let samplekey = sample.iter().map(|v| v.to_string()).join(",");
            if let Some(&first) = dups.get(&samplekey) {
                to_rm.insert(sample.idx, first);
                indices.push(sample.idx);
            } else {
                dups.insert(samplekey, sample.idx);
            }
        }

        indices.sort();
        for &rmi in indices.iter().rev() {
            let base = *to_rm.get(&rmi).unwrap();
            sol.counts[base] += sol.counts[rmi];
            sol.counts.remove(rmi);
            for c in sol.samples.values_mut() {
                c.remove(rmi);
            }
            for c in sol.constraints.values_mut() {
                c.remove(rmi);
            }
            for c in sol.variable_bounds.values_mut() {
                c.remove(rmi);
            }
            if let Some(v) = sol.raw_energies.as_mut() {
                v.remove(rmi);
            }
            if let Some(v) = sol.obj_values.as_mut() {
                v.remove(rmi);
            }
            if let Some(v) = sol.feasible.as_mut() {
                v.remove(rmi);
            }
        }
    }

    /// Compares two solutions field by field: floats by their bits, order included.
    fn same(a: &Solution, b: &Solution) -> Result<(), String> {
        let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
        let obits = |v: &Option<Vec<f64>>| v.as_deref().map(bits);
        let raw = |c: &Column| match c {
            Column::Binary(e) => bits(&e.0),
            Column::Spin(e) => bits(&e.0),
            Column::Integer(e) => bits(&e.0),
            Column::Real(e) => bits(&e.0),
        };
        if a.samples.len() != b.samples.len() {
            return Err("number of columns".into());
        }
        for ((na, ca), (nb, cb)) in a.samples.iter().zip(&b.samples) {
            if na != nb || std::mem::discriminant(ca) != std::mem::discriminant(cb) {
                return Err(format!("column {na} vs {nb}: name or type"));
            }
            if raw(ca) != raw(cb) {
                return Err(format!("column {na}: values"));
            }
        }
        if a.counts != b.counts {
            return Err("counts".into());
        }
        if obits(&a.raw_energies) != obits(&b.raw_energies) {
            return Err("raw_energies".into());
        }
        if obits(&a.obj_values) != obits(&b.obj_values) {
            return Err("obj_values".into());
        }
        if a.feasible != b.feasible {
            return Err("feasible".into());
        }
        if !a.constraints.iter().eq(&b.constraints) {
            return Err("constraints".into());
        }
        if !a.variable_bounds.iter().eq(&b.variable_bounds) {
            return Err("variable_bounds".into());
        }
        if a.timing != b.timing || a.sense != b.sense {
            return Err("timing or sense".into());
        }
        Ok(())
    }

    /// `aggregate` and every internal path give the same solution as the reference.
    fn check(s: &Solution) {
        let mut want = s.clone();
        reference(&mut want);
        let mut got = s.clone();
        got.aggregate().unwrap();
        let mut paths = vec![("aggregate".to_string(), got)];
        let mut got = s.clone();
        serial(&mut got);
        paths.push(("serial".to_string(), got));
        // The parallel path with pools of 1, 2, 3 and 8 threads, one block per
        // thread, and 3 blocks on 8 threads.
        #[cfg(feature = "parallel")]
        for (threads, blocks) in [(1, 1), (2, 2), (3, 3), (8, 8), (8, 3)] {
            let mut got = s.clone();
            let pool = crate::threads::pool(threads).unwrap();
            pool.install(|| sharded(&mut got, blocks));
            paths.push((format!("sharded, {threads} threads, {blocks} blocks"), got));
        }
        for (name, got) in paths {
            if let Err(e) = same(&want, &got) {
                panic!("{name}: {e}\ninput {s:?}\nwant {want:?}\ngot {got:?}");
            }
        }
    }

    fn sol(cols: Vec<(&str, Column)>, counts: Vec<usize>) -> Solution {
        let samples = cols.into_iter().map(|(n, c)| (n.to_string(), c)).collect();
        Solution {
            samples,
            counts,
            ..Default::default()
        }
    }

    fn aggregated(s: &Solution) -> Solution {
        let mut a = s.clone();
        a.aggregate().unwrap();
        a
    }

    #[test]
    fn nan_payloads_and_signs_are_one_value() {
        let nans = vec![
            f64::NAN,
            -f64::NAN,
            f64::from_bits(0x7ff8_0000_0000_0001),
            f64::from_bits(0x7ff0_0000_0000_0001), // signaling
            f64::from_bits(0xfff0_0000_0000_0002),
            1.0,
            f64::NAN,
        ];
        let n = nans.len();
        let s = sol(
            vec![
                ("r", Column::real(nans)),
                ("i", Column::integer(vec![0.0; n])),
            ],
            (1..=n).collect(),
        );
        check(&s);
        assert_eq!(aggregated(&s).counts, vec![1 + 2 + 3 + 4 + 5 + 7, 6]);
    }

    #[test]
    fn negative_zero_stays_distinct() {
        let s = sol(
            vec![
                ("r", Column::real(vec![0.0, -0.0, 0.0, -0.0, 0.0, 0.0])),
                // Rows 0 and 2 differ only by the sign of a binary zero, rows 2 and 5
                // only by a spin of 0.0: neither may become one packed bit.
                ("b", Column::binary(vec![-0.0, 0.0, 0.0, 0.0, -0.0, 0.0])),
                ("s", Column::spin(vec![-1.0, 1.0, -1.0, 1.0, -1.0, 0.0])),
            ],
            vec![1, 2, 3, 4, 5, 6],
        );
        check(&s);
        assert_eq!(aggregated(&s).counts, vec![6, 6, 3, 6]);
    }

    /// A binary `-0.0` in the second half of the rows only: a parallel path
    /// that packs the first half exactly must still compare that column by value.
    #[test]
    fn other_value_in_a_later_block() {
        let s = sol(
            vec![(
                "b",
                Column::binary(vec![0.0, 1.0, 0.0, 1.0, -0.0, 0.0, -0.0, 1.0]),
            )],
            vec![1; 8],
        );
        check(&s);
        assert_eq!(aggregated(&s).counts, vec![3, 3, 2]);
    }

    #[test]
    fn small_cases() {
        check(&Solution::default());
        // No columns: all rows are equal.
        check(&sol(vec![], vec![1, 2, 3]));
        check(&sol(vec![("x", Column::binary(vec![1.0]))], vec![4]));
        check(&sol(
            vec![
                ("x", Column::binary(vec![1.0; 5])),
                ("y", Column::spin(vec![-1.0; 5])),
            ],
            vec![1, 2, 3, 4, 5],
        ));
        check(&sol(
            vec![
                ("x", Column::binary(vec![0.0, 1.0])),
                ("y", Column::binary(vec![1.0, 1.0])),
            ],
            vec![1, 1],
        ));
    }

    #[test]
    fn evaluated_fields_follow_the_kept_rows() {
        let mut s = sol(
            vec![
                ("b", Column::binary(vec![1.0, 0.0, 1.0, 1.0, 0.0, 1.0])),
                ("s", Column::spin(vec![-1.0, 1.0, -1.0, -1.0, 1.0, 1.0])),
                ("i", Column::integer(vec![3.0, -2.0, 3.0, 3.0, -2.0, 3.0])),
                ("r", Column::real(vec![0.5, 0.25, 0.5, 0.5, 0.25, 0.5])),
            ],
            vec![1, 2, 3, 4, 5, 6],
        );
        let f = |k: usize| {
            (0..6)
                .map(|r| (r * 7 + k).is_multiple_of(3))
                .collect::<Vec<_>>()
        };
        s.raw_energies = Some(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        s.obj_values = Some(vec![-1.0, -2.0, -3.0, -4.0, -5.0, -6.0]);
        s.feasible = Some(f(0));
        s.constraints = [("c1".to_string(), f(1)), ("c0".to_string(), f(2))]
            .into_iter()
            .collect();
        s.variable_bounds = ["b", "s", "i", "r"]
            .iter()
            .enumerate()
            .map(|(k, v)| (v.to_string(), f(k)))
            .collect();
        check(&s);
    }

    /// Binary columns and one other vector: the parallel path copies it
    /// without a parallel region.
    #[test]
    fn one_other_vector() {
        let mut s = sol(
            vec![("b", Column::binary(vec![1.0, 0.0, 1.0, 1.0, 0.0]))],
            vec![1, 2, 3, 4, 5],
        );
        s.feasible = Some(vec![true, false, false, true, true]);
        check(&s);
        s.feasible = None;
        s.raw_energies = Some(vec![1.0, 2.0, 3.0, 4.0, 5.0]);
        check(&s);
    }

    #[test]
    fn many_binary_columns() {
        let mut rng = StdRng::seed_from_u64(1);
        let rows: Vec<Vec<f64>> = (0..20)
            .map(|_| (0..130).map(|_| rng.random_range(0..2) as f64).collect())
            .collect();
        let pick: Vec<usize> = (0..300).map(|_| rng.random_range(0..20)).collect();
        let cols = (0..130)
            .map(|j| {
                let c = Column::binary(pick.iter().map(|&p| rows[p][j]).collect());
                (format!("x{j}"), c)
            })
            .collect();
        check(&Solution {
            samples: cols,
            counts: (0..300).map(|i| i % 5 + 1).collect(),
            ..Default::default()
        });
    }

    /// Random small solutions over few values per type, so that most rows repeat.
    #[test]
    fn random_against_old() {
        let mut rng = StdRng::seed_from_u64(2);
        let real = [
            0.0,
            -0.0,
            1.0,
            0.1 + 0.2,
            0.3,
            f64::INFINITY,
            -f64::INFINITY,
            f64::NAN,
            -f64::NAN,
            f64::MIN_POSITIVE,
        ];
        for _ in 0..300 {
            let rows = rng.random_range(0..40);
            let ncols = rng.random_range(0..80);
            let mut cols = IndexMap::new();
            for j in 0..ncols {
                let k = rng.random_range(0..10);
                let mut pick = |vals: &[f64]| {
                    (0..rows)
                        .map(|_| vals[rng.random_range(0..vals.len())])
                        .collect::<Vec<_>>()
                };
                let c = match k {
                    0..4 => Column::binary(pick(&[0.0, 1.0])),
                    4..6 => Column::spin(pick(&[-1.0, 1.0])),
                    6 => Column::binary(pick(&[0.0, 1.0, -0.0])),
                    7 => Column::integer(pick(&[-1.0, 0.0, 2.0])),
                    _ => Column::real(pick(&real)),
                };
                cols.insert(format!("v{j}"), c);
            }
            let counts = (0..rows).map(|_| rng.random_range(1..5)).collect();
            let mut s = Solution {
                samples: cols,
                counts,
                ..Default::default()
            };
            if rng.random_range(0..2) == 0 {
                s.obj_values = Some((0..rows).map(|_| rng.random::<f64>()).collect());
                s.feasible = Some((0..rows).map(|_| rng.random_range(0..2) == 0).collect());
                s.constraints.insert(
                    "c".into(),
                    (0..rows).map(|_| rng.random_range(0..2) == 0).collect(),
                );
            }
            check(&s);
        }
    }

    /// Random solutions with only the two allowed values in binary and spin
    /// columns, so that the parallel path does not fall back to the serial
    /// one. Rows come from a small pool, so most repeat.
    #[test]
    fn random_allowed_values() {
        let mut rng = StdRng::seed_from_u64(3);
        for _ in 0..100 {
            let rows = rng.random_range(0..300);
            let ncols = rng.random_range(0..140);
            let d = rng.random_range(1..30);
            let pick: Vec<usize> = (0..rows).map(|_| rng.random_range(0..d)).collect();
            let mut cols = IndexMap::new();
            for j in 0..ncols {
                let k = rng.random_range(0..4);
                let vals: &[f64] = [
                    &[0.0, 1.0][..],
                    &[0.0, 1.0],
                    &[-1.0, 1.0],
                    &[0.5, -0.0, f64::NAN],
                ][k];
                let pool: Vec<f64> = (0..d)
                    .map(|_| vals[rng.random_range(0..vals.len())])
                    .collect();
                let v = pick.iter().map(|&p| pool[p]).collect();
                let c = [Column::binary, Column::binary, Column::spin, Column::real][k](v);
                cols.insert(format!("v{j}"), c);
            }
            let counts = (0..rows).map(|_| rng.random_range(1..5)).collect();
            let mut s = Solution {
                samples: cols,
                counts,
                ..Default::default()
            };
            // Zero, one or several other vectors to copy.
            let flags = |rng: &mut StdRng| (0..rows).map(|_| rng.random_range(0..2) == 0).collect();
            match rng.random_range(0..4) {
                0 => s.feasible = Some(flags(&mut rng)),
                1 => s.raw_energies = Some(pick.iter().map(|&p| p as f64).collect()),
                2 => {
                    s.obj_values = Some((0..rows).map(|_| rng.random::<f64>()).collect());
                    s.constraints.insert("c".into(), flags(&mut rng));
                    s.variable_bounds.insert("v0".into(), flags(&mut rng));
                }
                _ => {}
            }
            check(&s);
        }
    }

    /// All rows with one hash: the chain of distinct rows per hash.
    #[test]
    fn hash_collisions() {
        let vals = [3, 1, 3, 2, 1, 1, 4, 2];
        let mut counts = vec![1, 2, 3, 4, 5, 6, 7, 8];
        let kept = group(&[7; 8], &mut counts, |a, b| vals[a] == vals[b]);
        assert_eq!(kept, vec![0, 1, 3, 6]);
        assert_eq!([counts[0], counts[1], counts[3], counts[6]], [4, 13, 12, 7]);
    }

    #[test]
    fn vectors_of_another_length_are_an_error() {
        let s = sol(
            vec![("x", Column::binary(vec![1.0, 1.0, 0.0]))],
            vec![1, 2, 3],
        );
        let mut broken = [
            s.clone(),
            s.clone(),
            s.clone(),
            s.clone(),
            s.clone(),
            s.clone(),
        ];
        broken[0].counts.pop();
        broken[1].raw_energies = Some(vec![0.0; 2]);
        broken[2].obj_values = Some(vec![0.0; 4]);
        broken[3].feasible = Some(vec![true]);
        broken[4].constraints.insert("c".into(), vec![true; 2]);
        broken[5].variable_bounds.insert("x".into(), vec![]);
        for b in broken {
            let mut a = b.clone();
            let err = a.aggregate().unwrap_err();
            assert!(
                matches!(err, LunaModelError::SampleIncorrectLength(_)),
                "{err}"
            );
            same(&a, &b).unwrap();
        }
        // Columns of different lengths are an error: they define no rows.
        let mut a = sol(
            vec![
                ("x", Column::binary(vec![1.0, 1.0])),
                ("y", Column::binary(vec![1.0])),
            ],
            vec![1, 1],
        );
        assert!(a.aggregate().is_err());
    }

    /// Without duplicates nothing changes, so the lengths do not matter.
    #[test]
    fn vectors_of_another_length_without_duplicates_stay() {
        let mut s = sol(vec![("x", Column::binary(vec![1.0, 0.0]))], vec![]);
        s.obj_values = Some(vec![0.5]);
        let mut a = s.clone();
        a.aggregate().unwrap();
        same(&a, &s).unwrap();
    }
}
