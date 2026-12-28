//! Binary unit database for Zarya voice packs.
//!
//! Layout (all integers little-endian):
//!   nA keys + offsets (left-half context index)
//!   nC candidate ids (left half)
//!   nD keys + offsets (right-half context index)
//!   nF candidate ids (right half)
//!   nrec records: rec10 (10 feature bytes each), aligned rec20 (20 bytes:
//!   start/dur/flag and padding). Context key = 89*(89*code(left)+code(cur))+code(right).

#[derive(Clone, Copy, Debug)]
pub struct Rec {
    pub cid: u32,
    pub start: u32,
    pub dur: u32,
    pub flag: u32,
    pub rec10: [u8; 10],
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
        Ok(Self {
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
            nrec,
        })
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
