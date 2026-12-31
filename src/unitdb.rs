//! Binary unit database for Zarya voice packs.
//!
//! Layout (all integers little-endian):
//!   nA keys + offsets (left-half context index)
//!   nC candidate ids (left half)
//!   nD keys + offsets (right-half context index)
//!   nF candidate ids (right half)
//!   nrec records: rec10 (10 feature bytes each), aligned rec20 (20 bytes:
//!   start/dur/flag and edge features), optional join and context tables.
//! Context key = 89*(89*code(left)+code(cur))+code(right).

#[derive(Clone, Copy, Debug)]
pub struct Rec {
    pub cid: u32,
    pub start: u32,
    pub dur: u32,
    pub flag: u32,
    pub rec10: [u8; 10],
}

impl Rec {
    pub(crate) fn unbroken_end(self) -> Option<u32> {
        (self.flag == 0 && self.dur > 0).then(|| self.start + self.dur)
    }

    /// Neighbouring timestamps are quantized independently. Use a single
    /// cut even if rounding puts the two labels up to 0.3 ms apart.
    pub(crate) fn follows(self, end: Option<u32>) -> bool {
        end.is_some_and(|t| {
            self.start.abs_diff(t) <= 3 && self.start + self.dur > t && self.dur > 0
        })
    }

    pub(crate) fn next_starts(self) -> impl Iterator<Item = u32> {
        self.unbroken_end().into_iter().flat_map(|t| {
            [0, -1, 1, -2, 2, -3, 3]
                .into_iter()
                .filter_map(move |delta| t.checked_add_signed(delta))
        })
    }
}

pub struct UnitDb {
    data: Vec<u8>,
    keys_a: Vec<u32>,
    offs_a: Vec<u32>,
    keys_d: Vec<u32>,
    offs_d: Vec<u32>,
    n_c: usize,
    n_f: usize,
    c_off: usize,
    f_off: usize,
    rec10_off: usize,
    rec20_off: usize,
    join_offset: Option<usize>,
    contexts: Vec<ContextCosts>,
    pub(crate) timing: crate::timing::Timing,
    pub nrec: usize,
}

const PHONE_CODES: u32 = 89;
const WILDCARD: u32 = PHONE_CODES - 1;
const MAX_CONTEXT: u32 = PHONE_CODES.pow(3) - 1;
const INDEX_MAGIC: &[u8; 8] = b"ZARYAUB1";
const RECORD_FEATURE_BYTES: usize = 10;
const RECORD_BYTES: usize = 20;
const LEGACY_HEADER_LENGTH_FIELD: usize = 4 + 8 + 8;
const LEGACY_SYNTHETIC_HEADER_BYTES: usize = 144;

const HALF_LISTS: usize = WILDCARD as usize * 2;
const SPECTRAL_CODES: usize = 128;
const BANDS: usize = 3;
const MATRIX_SIZE: usize = SPECTRAL_CODES * SPECTRAL_CODES;
const PHONE_COUNT: usize = crate::g2p::RAW_PHONE_ALPHABET.len();
const CONTEXT_FIELDS: usize = 4;

/// A separate phone clustering is used for each neighbour of each half.
/// The symmetric table stores its upper triangle including the diagonal.
struct ContextCosts {
    start: usize,
    classes: usize,
    count: usize,
}

fn aligned(n: usize) -> usize {
    (n + 3) & !3
}

fn parse_contexts(data: &[u8], mut start: usize) -> Option<Vec<ContextCosts>> {
    let count = PHONE_COUNT * CONTEXT_FIELDS * 2;
    let mut result = Vec::with_capacity(count);
    for _ in 0..count {
        // The row offsets uniquely identify the order of the triangle.
        // Capacity and cluster assignments vary by voice and neighbour.
        let mut found = None;
        for n in 1..=PHONE_COUNT {
            let classes = start.checked_add(aligned(n * (n + 1)))?;
            let rows = classes.checked_add(aligned(PHONE_COUNT))?;
            let Some(indices) = data.get(rows..rows.checked_add(aligned(n * 2))?) else {
                break;
            };
            if indices[..2] != [0, 0]
                || !indices.chunks_exact(2).take(n).enumerate().all(|(i, v)| {
                    usize::from(u16::from_le_bytes([v[0], v[1]])) == i * (2 * n - i - 1) / 2
                })
                || data[classes..classes + PHONE_COUNT].iter().copied().max()? as usize != n - 1
            {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some((
                ContextCosts {
                    start,
                    classes,
                    count: n,
                },
                rows + indices.len(),
            ));
        }
        let (table, next) = found?;
        result.push(table);
        start = next;
    }
    Some(result)
}

/// Two short spectral observations on each side of a half-unit, followed by
/// the pitch codes at its entrance and exit. Zero pitch denotes unvoiced audio.
#[derive(Clone, Copy, Default)]
pub(crate) struct Edges {
    pub frames: [[u8; BANDS]; 4],
    pub pitch: [u8; 2],
}

pub(crate) struct JoinTables<'a>(&'a [u8]);

impl JoinTables<'_> {
    pub fn distance(&self, left: &Edges, right: &Edges) -> u32 {
        let mut total = 0;
        for band in 0..BANDS {
            let cost = |a: u8, b: u8| {
                u32::from(
                    self.0[band * MATRIX_SIZE + usize::from(a) * SPECTRAL_CODES + usize::from(b)],
                )
            };
            let [_, _, a, b] = left.frames;
            let [c, d, _, _] = right.frames;
            // Emphasize the two observations immediately next to the cut,
            // then compare their time neighbours to detect changing spectra.
            total += 2 * cost(a[band], d[band]) + cost(b[band], d[band]) + cost(a[band], c[band]);
        }
        total
    }
}

/// Extra tables are optional. Recognize them by the complete per-symbol
/// index and the shape of the embedded distance matrices.
fn join_table_offset(trailer: &[u8], records: usize) -> Option<usize> {
    let start = HALF_LISTS * (std::mem::size_of::<u32>() + std::mem::size_of::<u16>());
    let tables = trailer.get(start..start + BANDS * MATRIX_SIZE)?;
    let mut next = 0;
    for i in 0..HALF_LISTS {
        let offset = u32_at(trailer, i * 4).ok()? as usize;
        let pos = HALF_LISTS * 4 + i * 2;
        let len = usize::from(u16::from_le_bytes([trailer[pos], trailer[pos + 1]]));
        if len != 0 {
            if offset != next {
                return None;
            }
            next = next.checked_add(len)?;
        }
    }
    if next != records || next == 0 || tables.iter().all(|&x| x == 0) {
        return None;
    }
    for matrix in tables.chunks_exact(MATRIX_SIZE) {
        for i in 0..SPECTRAL_CODES {
            for j in 0..i {
                if matrix[i * SPECTRAL_CODES + j] != matrix[j * SPECTRAL_CODES + i] {
                    return None;
                }
            }
        }
    }
    Some(start)
}

struct Index {
    keys: Vec<u32>,
    offsets: Vec<u32>,
    candidates: usize,
    count: usize,
}

fn u32_at(d: &[u8], off: usize) -> Result<u32, String> {
    let bytes = off
        .checked_add(4)
        .and_then(|end| d.get(off..end))
        .ok_or_else(|| format!("unitdb truncated at byte {off}"))?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}

fn read_u32_vec(d: &[u8], off: usize, n: usize) -> Result<Vec<u32>, String> {
    if n.checked_mul(4)
        .and_then(|bytes| off.checked_add(bytes))
        .map_or(true, |e| e > d.len())
    {
        return Err(format!("unitdb array out of range off={off:#x} n={n}"));
    }
    let mut v = Vec::with_capacity(n);
    for i in 0..n {
        let p = off + i * 4;
        v.push(u32::from_le_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]]));
    }
    Ok(v)
}

fn take_index(
    data: &[u8],
    pos: usize,
    keys_count: usize,
    candidate_count: usize,
) -> Result<(Index, usize), String> {
    let keys = read_u32_vec(data, pos, keys_count)?;
    let offsets_pos = pos + 4 * keys_count;
    let offsets = read_u32_vec(data, offsets_pos, keys_count)?;
    let candidates = offsets_pos + 4 * keys_count;
    let end = candidate_count
        .checked_mul(4)
        .and_then(|n| candidates.checked_add(n))
        .filter(|&end| end <= data.len())
        .ok_or("unitdb candidate list is truncated")?;
    if keys.windows(2).any(|p| p[0] >= p[1])
        || keys.last().is_some_and(|&key| key > MAX_CONTEXT)
        || offsets.first().is_some_and(|&offset| offset != 0)
        || offsets.windows(2).any(|p| p[0] > p[1])
        || offsets
            .last()
            .is_some_and(|&offset| offset as usize >= candidate_count)
        || (keys.is_empty() && candidate_count != 0)
    {
        return Err("invalid unitdb context index".into());
    }
    Ok((
        Index {
            keys,
            offsets,
            candidates,
            count: candidate_count,
        },
        end,
    ))
}

/// In the legacy index, the sorted context keys end where the first offset
/// (zero) begins. The last wildcard list contains sequential record ids.
fn legacy_index_prefix(data: &[u8], start: usize) -> Result<(usize, usize, usize), String> {
    let mut previous = u32_at(data, start)?;
    if previous > MAX_CONTEXT {
        return Err("invalid first unitdb context key".into());
    }
    let mut count = 1;
    while count <= MAX_CONTEXT as usize {
        let next = u32_at(data, start + count * 4)?;
        if next == 0 {
            break;
        }
        if next <= previous || next > MAX_CONTEXT {
            return Err("invalid legacy unitdb key ordering".into());
        }
        previous = next;
        count += 1;
    }
    let offsets = read_u32_vec(data, start + count * 4, count)?;
    if offsets.first() != Some(&0) || offsets.windows(2).any(|p| p[0] > p[1]) {
        return Err("invalid legacy unitdb offsets".into());
    }
    let candidates = start + count * 8;
    let last_list = (*offsets.last().unwrap() as usize)
        .checked_mul(4)
        .and_then(|n| candidates.checked_add(n))
        .ok_or("legacy unitdb last list overflow")?;
    Ok((count, candidates, last_list))
}

fn sequential_ids_end(data: &[u8], start: usize) -> Result<usize, String> {
    let mut previous = u32_at(data, start)?;
    let mut pos = start + 4;
    loop {
        let next = u32_at(data, pos)?;
        if previous.checked_add(1) != Some(next) {
            return Ok(pos);
        }
        previous = next;
        pos += 4;
    }
}

fn read_legacy(data: &[u8]) -> Result<(Index, Index, usize, usize), String> {
    let start = u32_at(data, LEGACY_HEADER_LENGTH_FIELD)? as usize;
    if start < LEGACY_HEADER_LENGTH_FIELD + 4 || start % 4 != 0 {
        return Err("invalid unitdb header length".into());
    }
    let (left_keys, left_candidates, left_last) = legacy_index_prefix(data, start)?;
    let right_start = sequential_ids_end(data, left_last)?;
    let (left, _) = take_index(data, start, left_keys, (right_start - left_candidates) / 4)?;
    let (right_keys, right_candidates, right_last) = legacy_index_prefix(data, right_start)?;
    // The highest candidate id is followed by the total record count,
    // then the feature block. The count completes the final sequence.
    let record_start = sequential_ids_end(data, right_last)?;
    let count_pos = record_start
        .checked_sub(4)
        .filter(|&p| p > right_last)
        .ok_or("legacy unitdb record count is missing")?;
    let nrec = u32_at(data, count_pos)? as usize;
    let (right, _) = take_index(
        data,
        right_start,
        right_keys,
        (count_pos - right_candidates) / 4,
    )?;
    Ok((left, right, nrec, record_start))
}

/// Older generated test packs used padded key and candidate tables. The
/// padding has explicit sentinel values, so it remains possible to read
/// these packs without relying on fixed table lengths.
fn read_padded_index(data: &[u8], start: usize) -> Result<(Index, usize), String> {
    let mut used = 0;
    while u32_at(data, start + used * 4)? <= MAX_CONTEXT {
        used += 1;
    }
    let mut padded = used;
    while u32_at(data, start + padded * 4)? == u32::MAX {
        padded += 1;
    }
    if used == 0 || padded == used {
        return Err("invalid padded unitdb key table".into());
    }
    let keys = read_u32_vec(data, start, used)?;
    let offsets = read_u32_vec(data, start + padded * 4, used)?;
    let candidates = start + padded * 8;
    let mut end = candidates;
    while u32_at(data, end)? == 0 {
        end += 4;
    }
    let count = (end - candidates) / 4;
    if keys.windows(2).any(|p| p[0] >= p[1])
        || offsets.first() != Some(&0)
        || offsets.windows(2).any(|p| p[0] > p[1])
        || offsets.last().is_some_and(|&o| o as usize >= count)
    {
        return Err("invalid padded unitdb offsets".into());
    }
    // Ignore the old zero padding after the usable candidate records.
    let count = u32_at(data, start + (padded + used) * 4)? as usize;
    if count > (end - candidates) / 4 || offsets.last().is_some_and(|&o| o as usize >= count) {
        return Err("invalid padded unitdb candidate count".into());
    }
    Ok((
        Index {
            keys,
            offsets,
            candidates,
            count,
        },
        end,
    ))
}

impl UnitDb {
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let data = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Self::from_bytes(data)
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self, String> {
        let (left, right, nrec, rec10_off) = if data.starts_with(INDEX_MAGIC) {
            let mut fields = INDEX_MAGIC.len();
            let sizes = read_u32_vec(&data, fields, 5)?;
            fields += 5 * 4;
            let (left, next) = take_index(&data, fields, sizes[0] as usize, sizes[1] as usize)?;
            let (right, next) = take_index(&data, next, sizes[2] as usize, sizes[3] as usize)?;
            (left, right, sizes[4] as usize, next)
        } else if data.starts_with(&[255, 254, 0, 0]) {
            read_legacy(&data)?
        } else if data
            .get(..LEGACY_SYNTHETIC_HEADER_BYTES)
            .is_some_and(|h| h.iter().all(|&b| b == 0))
        {
            let (left, next) = read_padded_index(&data, LEGACY_SYNTHETIC_HEADER_BYTES)?;
            let (right, next) = read_padded_index(&data, next)?;
            (left, right, u32_at(&data, next)? as usize, next + 4)
        } else {
            return Err("unrecognized unitdb header".into());
        };
        let rec20_off = nrec
            .checked_mul(RECORD_FEATURE_BYTES)
            .and_then(|size| size.checked_add(3))
            .and_then(|size| rec10_off.checked_add(size & !3))
            .ok_or_else(|| format!("unitdb record count overflow: {nrec}"))?;
        if nrec
            .checked_mul(RECORD_BYTES)
            .and_then(|size| rec20_off.checked_add(size))
            .map_or(true, |e| e > data.len())
        {
            return Err(format!(
                "unitdb record block out of range nrec={nrec} rec20={rec20_off:#x}"
            ));
        }
        for index in [&left, &right] {
            let records = &data[index.candidates..index.candidates + index.count * 4];
            if records
                .chunks_exact(4)
                .any(|record| u32::from_le_bytes(record.try_into().unwrap()) as usize >= nrec)
            {
                return Err("unitdb candidate refers to an absent record".into());
            }
        }
        let end = rec20_off + nrec * RECORD_BYTES;
        let join_offset = join_table_offset(&data[end..], nrec).map(|p| end + p);
        let contexts = join_offset
            .and_then(|offset| parse_contexts(&data, offset + BANDS * MATRIX_SIZE))
            .unwrap_or_default();
        let mut db = Self {
            data,
            keys_a: left.keys,
            offs_a: left.offsets,
            keys_d: right.keys,
            offs_d: right.offsets,
            n_c: left.count,
            n_f: right.count,
            c_off: left.candidates,
            f_off: right.candidates,
            rec10_off,
            rec20_off,
            join_offset,
            contexts,
            timing: crate::timing::Timing::default(),
            nrec,
        };
        if db.join_offset.is_some() {
            db.timing = crate::timing::Timing::from_pack(&db);
        }
        Ok(db)
    }

    pub(crate) fn join_tables(&self) -> Option<JoinTables<'_>> {
        let offset = self.join_offset?;
        Some(JoinTables(&self.data[offset..offset + BANDS * MATRIX_SIZE]))
    }

    pub(crate) fn context_cost(
        &self,
        phone: u8,
        left: bool,
        neighbours: [u8; 4],
        rec: &Rec,
    ) -> Option<u32> {
        let base = usize::from(phone) * CONTEXT_FIELDS * 2 + usize::from(!left);
        let f = rec.rec10;
        let mut total = 0;
        for (i, candidate) in [f[4], f[6], f[3], f[7]].into_iter().enumerate() {
            let wanted = neighbours[i];
            let table = self.contexts.get(base + 2 * i)?;
            if candidate == wanted {
                continue;
            }
            if usize::from(candidate.max(wanted)) >= PHONE_COUNT {
                return None;
            }
            let class = |c: u8| usize::from(self.data[table.classes + c as usize]);
            let a = class(candidate);
            let b = class(wanted);
            let row = a.min(b);
            let index = row * (2 * table.count - row - 1) / 2 + a.max(b);
            let pos = table.start + 2 * index;
            total += u32::from(u16::from_le_bytes([self.data[pos], self.data[pos + 1]]));
        }
        Some(total)
    }

    pub(crate) fn edges(&self, id: u32) -> Option<Edges> {
        if id as usize >= self.nrec {
            return None;
        }
        let start = self.rec20_off + id as usize * RECORD_BYTES;
        let bytes = &self.data[start..start + RECORD_BYTES];
        let mut edges = Edges::default();
        if bytes[6..18]
            .iter()
            .any(|&v| usize::from(v) >= SPECTRAL_CODES)
        {
            return None;
        }
        for (frame, codes) in edges
            .frames
            .iter_mut()
            .zip(bytes[6..18].chunks_exact(BANDS))
        {
            frame.copy_from_slice(codes);
        }
        edges.pitch.copy_from_slice(&bytes[18..20]);
        Some(edges)
    }

    #[inline]
    pub fn rec(&self, cid: u32) -> Rec {
        let ci = cid as usize;
        if ci >= self.nrec {
            return Rec {
                cid,
                start: 0,
                dur: 0,
                flag: 0,
                rec10: [0; 10],
            };
        }
        let p10 = self.rec10_off + ci * 10;
        let p20 = self.rec20_off + ci * RECORD_BYTES;
        let mut rec10 = [0u8; 10];
        if p10 + 10 <= self.data.len() {
            rec10.copy_from_slice(&self.data[p10..p10 + 10]);
        }
        let raw_start = u32::from_le_bytes([
            self.data[p20],
            self.data[p20 + 1],
            self.data[p20 + 2],
            self.data[p20 + 3],
        ]);
        let flag = raw_start >> 31;
        let start = raw_start & 0x7fff_ffff;
        let dur = ((self.data[p20 + 4] as u32) << 4) | ((self.data[p20 + 5] as u32) >> 4);
        Rec {
            cid,
            start,
            dur,
            flag,
            rec10,
        }
    }

    #[inline]
    pub fn rec_dur(&self, cid: u32) -> u32 {
        let ci = cid as usize;
        if ci >= self.nrec {
            return 0;
        }
        let p20 = self.rec20_off + ci * RECORD_BYTES;
        ((self.data[p20 + 4] as u32) << 4) | ((self.data[p20 + 5] as u32) >> 4)
    }

    #[inline]
    pub fn rec_start(&self, cid: u32) -> u32 {
        let ci = cid as usize;
        if ci >= self.nrec {
            return 0;
        }
        let p20 = self.rec20_off + ci * RECORD_BYTES;
        let raw = u32::from_le_bytes([
            self.data[p20],
            self.data[p20 + 1],
            self.data[p20 + 2],
            self.data[p20 + 3],
        ]);
        raw & 0x7fff_ffff
    }

    /// End position of the final unit in 0.1 ms ticks.
    pub fn max_end_ticks(&self) -> u64 {
        (0..self.nrec)
            .filter_map(|id| {
                let dur = self.rec_dur(id as u32);
                (dur > 0).then(|| self.rec_start(id as u32) as u64 + dur as u64)
            })
            .max()
            .unwrap_or(0)
    }

    fn lower_bound(keys: &[u32], k: u32) -> usize {
        let (mut lo, mut hi) = (0usize, keys.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if keys[mid] < k {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    fn find_key(keys: &[u32], k: u32) -> Option<usize> {
        let i = Self::lower_bound(keys, k);
        if i < keys.len() && keys[i] == k {
            Some(i)
        } else {
            None
        }
    }

    /// Look up candidate ids for `current` between `left` and `right`
    /// (raw bytes; 0 = no context). `left_half` selects the left-half table,
    /// otherwise the right-half table.
    pub fn lookup(&self, current: u8, left: u8, right: u8, left_half: bool) -> Vec<u32> {
        let mut out = Vec::new();
        self.lookup_into(current, left, right, left_half, &mut out);
        out
    }

    /// Allocation-free lookup into a caller-owned buffer.
    pub fn lookup_into(
        &self,
        current: u8,
        left: u8,
        right: u8,
        left_half: bool,
        out: &mut Vec<u32>,
    ) {
        out.clear();
        let co = |b: u8| -> u32 {
            if b < b'#' {
                WILDCARD
            } else {
                u32::from(b - b'#').min(WILDCARD)
            }
        };
        let cl = co(left);
        let cc = co(current);
        let cr = co(right);
        let (keys, offs, n, cand_off, end) = if left_half {
            (
                &self.keys_a[..],
                &self.offs_a[..],
                self.keys_a.len(),
                self.c_off,
                self.n_c,
            )
        } else {
            (
                &self.keys_d[..],
                &self.offs_d[..],
                self.keys_d.len(),
                self.f_off,
                self.n_f,
            )
        };
        let key = |left, right| PHONE_CODES * (PHONE_CODES * left + cc) + right;
        let context = key(cl, cr);
        let one_wildcard = if left_half {
            key(cl, WILDCARD)
        } else {
            key(WILDCARD, cr)
        };
        let both_wildcard = key(WILDCARD, WILDCARD);
        let fallbacks = [context, one_wildcard, both_wildcard];
        for (index, key) in fallbacks.into_iter().enumerate() {
            if fallbacks[..index].contains(&key) {
                continue;
            }
            let Some(i) = Self::find_key(keys, key) else {
                continue;
            };
            let o = offs[i] as usize;
            let e = if i + 1 < n { offs[i + 1] as usize } else { end };
            if e < o || e > end {
                continue;
            }
            let start = cand_off + o * 4;
            let finish = cand_off + e * 4;
            let Some(slice) = self.data.get(start..finish) else {
                continue;
            };
            out.reserve(e - o);
            for record in slice.chunks_exact(4) {
                let cid = u32::from_le_bytes(record.try_into().unwrap());
                if (cid as usize) < self.nrec && self.rec_dur(cid) > 0 {
                    out.push(cid);
                }
            }
            if !out.is_empty() {
                break;
            }
        }
    }

    pub fn info(&self) -> String {
        format!("unitdb nrec={} samples={}", self.nrec, self.data.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_join_tables_require_contiguous_lists_and_symmetric_costs() {
        let start = HALF_LISTS * 6;
        let mut bytes = vec![0; start + BANDS * MATRIX_SIZE];
        bytes[HALF_LISTS * 4] = 2;
        assert!(join_table_offset(&bytes, 2).is_none());
        bytes[start + 1] = 9;
        assert!(join_table_offset(&bytes, 2).is_none());
        bytes[start + SPECTRAL_CODES] = 9;
        assert_eq!(join_table_offset(&bytes, 2), Some(start));
        assert!(join_table_offset(&bytes, 3).is_none());
        assert!(join_table_offset(&bytes[1..], 2).is_none());
        let mut right = Edges::default();
        right.frames[1][0] = 1;
        let tables = JoinTables(&bytes[start..]);
        assert_eq!(tables.distance(&Edges::default(), &right), 27);
        bytes[0] = 1;
        assert!(join_table_offset(&bytes, 2).is_none());
    }

    #[test]
    fn pack_context_distances_are_symmetric() {
        let Some(dir) = std::env::var_os("ZARYA_TEST_PACK") else {
            return;
        };
        let db = UnitDb::load(&std::path::PathBuf::from(dir).join("unitdb.dat")).unwrap();
        let Some(offset) = db.join_offset else { return };
        if offset + BANDS * MATRIX_SIZE == db.data.len() {
            return;
        }
        assert_eq!(db.contexts.len(), PHONE_COUNT * CONTEXT_FIELDS * 2);
        let mut unit = db.rec(0);
        for t in 0..PHONE_COUNT as u8 {
            unit.rec10[4] = 0;
            let forward = db.context_cost(t, true, [1, 0, 0, 0], &unit).unwrap();
            unit.rec10[4] = 1;
            let reverse = db.context_cost(t, true, [0, 0, 0, 0], &unit).unwrap();
            assert_eq!(forward, reverse);
        }
    }

    #[test]
    fn context_table_shape_and_class_bounds_are_checked() {
        let count = PHONE_COUNT * 2 * CONTEXT_FIELDS;
        let mut table = vec![0u8; aligned(6) + aligned(PHONE_COUNT)];
        table[2] = 12;
        table[8] = 1;
        table.extend_from_slice(&[0, 0, 1, 0]);
        let mut bytes = table.repeat(count);
        let parsed = parse_contexts(&bytes, 0).unwrap();
        assert_eq!(parsed.len(), count);
        assert_eq!(parsed[1].start, table.len());
        assert_eq!(parsed[0].count, 2);
        assert!(parse_contexts(&bytes[..bytes.len() - 1], 0).is_none());
        bytes[8] = 2;
        assert!(parse_contexts(&bytes, 0).is_none());
    }
}
