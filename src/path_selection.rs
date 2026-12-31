//! Bounded Viterbi search over the two half-unit lists of each phone.
//! All scoring uses the in-memory index. Only the winning path needs PCM.
use crate::g2p::RAW_PHONE_ALPHABET;
use crate::selector::{is_voiced_raw, is_vowel_raw, HalfChoice};
use crate::unitdb::{Edges, JoinTables, Rec, UnitDb};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

const WIDTH: usize = 24;

#[derive(Clone, Copy)]
struct State {
    unit: Rec,
    edges: Edges,
    cost: f32,
    parent: usize,
}

fn context(phone: u8) -> u8 {
    RAW_PHONE_ALPHABET
        .bytes()
        .position(|c| c == phone)
        .unwrap_or(RAW_PHONE_ALPHABET.len() - 1) as u8
}

fn consecutive(left: Rec, right: Rec) -> bool {
    right.follows(left.unbroken_end())
}

/// A voiceless release may stand alone if it leads into the right sound
/// and covers the planned onset without adding an unrelated closure.
pub(crate) fn initial_release(
    db: &UnitDb,
    phone: u8,
    next: u8,
    ticks: u32,
    ids: &mut Vec<u32>,
) -> Option<u32> {
    db.lookup_into(phone, b'#', next, false, ids);
    let after = context(next);
    ids.iter()
        .map(|&id| db.rec(id))
        .filter(|r| r.rec10[6] == after && r.dur.abs_diff(ticks) <= ticks / 4)
        .min_by_key(|r| (r.rec10[4] != context(b'#'), r.dur.abs_diff(ticks)))
        .map(|r| r.cid)
}

/// A complete utterance already present in the pack. Positions are in
/// 0.1 ms ticks, with one exclusive end per phone.
pub(crate) struct Recording {
    pub start: u32,
    pub ends: Vec<u32>,
}

/// Follow acoustic neighbours before pruning by duration or pitch. The
/// halves of an isolated letter can rank poorly in the individual lists,
/// even when a single unbroken recording covers the entire name.
pub(crate) fn recording(
    db: &UnitDb,
    phones: &[u8],
    durations: &[f64],
    cancel: Option<&AtomicBool>,
) -> Option<Recording> {
    if phones.len() != durations.len() + 2
        || durations.is_empty()
        || phones.first() != Some(&b'#')
        || phones.last() != Some(&b'#')
    {
        return None;
    }
    struct Run {
        last: Rec,
        span: Recording,
        release_only: bool,
        cost: f64,
    }
    let begin = |rec: Rec, release_only| Run {
        last: rec,
        span: Recording {
            start: rec.start,
            ends: Vec::new(),
        },
        release_only,
        cost: 0.0,
    };
    let mut runs: Vec<Run> = Vec::new();
    let mut ids = Vec::new();
    let mut units = HashMap::new();
    let stop = matches!(
        phones[1],
        b'p' | b'P' | b't' | b'T' | b'k' | b'K' | b'Q' | b'c'
    );
    for (pi, tri) in phones.windows(3).enumerate() {
        let before = context(tri[0]);
        let after = context(tri[2]);
        for left in [true, false] {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return None;
            }
            db.lookup_into(tri[1], tri[0], tri[2], left, &mut ids);
            units.clear();
            for (index, &id) in ids.iter().enumerate() {
                if index % 256 == 255 && cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return None;
                }
                let rec = db.rec(id);
                // Wildcard lookups may contain the same phone inside an
                // unrelated word. Require the recorded neighbours too.
                if rec.rec10[4] != before || rec.rec10[6] != after {
                    continue;
                }
                if pi == 0 && left {
                    runs.push(begin(rec, false));
                } else {
                    units.entry(rec.start).or_insert(rec);
                }
            }
            if pi == 0 && left {
                if runs.is_empty() && !stop {
                    return None;
                }
                continue;
            }
            runs.retain_mut(|run| {
                let Some(next) = run
                    .last
                    .next_starts()
                    .filter_map(|t| units.get(&t).copied())
                    .find(|&r| consecutive(run.last, r))
                else {
                    return false;
                };
                run.last = next;
                true
            });
            // Some stops at a true boundary have no closure unit. In
            // that case the release alone starts the recording.
            if pi == 0 && stop {
                for &id in &ids {
                    let rec = db.rec(id);
                    if rec.rec10[4] == before && rec.rec10[6] == after {
                        runs.push(begin(rec, true));
                    }
                }
            }
            if runs.is_empty() {
                return None;
            }
        }
        for run in &mut runs {
            let end = run.last.start + run.last.dur;
            let start = run.span.ends.last().copied().unwrap_or(run.span.start);
            run.cost += (f64::from(end - start) - durations[pi]).abs();
            run.span.ends.push(end);
        }
    }
    runs.into_iter()
        .min_by(|a, b| {
            a.release_only
                .cmp(&b.release_only)
                .then_with(|| a.cost.total_cmp(&b.cost))
        })
        .map(|r| r.span)
}

fn transition(tables: &JoinTables<'_>, left: &State, right: &State, both_voiced: bool) -> f32 {
    if consecutive(left.unit, right.unit) {
        return 0.0;
    }
    let distance = tables.distance(&left.edges, &right.edges) as f32;
    let a = left.edges.pitch[1];
    let b = right.edges.pitch[0];
    let pitch = if a >= 21 && b >= 21 {
        (a.abs_diff(b) as f32 * 0.032).min(0.52)
    } else if both_voiced {
        0.32
    } else {
        0.0
    };
    // Preserve uncut transitions. Penalize increasingly dissimilar spectra
    // more strongly when the waveform has a periodic carrier on both sides.
    let scale = if both_voiced { 1.0 } else { 0.65 };
    let spectral = if distance < 60.0 { 0.001 } else { 0.010 };
    0.21 + scale * (pitch + spectral * distance.min(230.0))
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Prosody {
    pub pitch: f32,
    pub stressed: bool,
    pub final_word: bool,
    pub rising: bool,
    pub final_syllable: bool,
    pub initial: bool,
    pub last: bool,
}

impl Prosody {
    fn cost(self, features: &[u8; 10], vowel: bool) -> f32 {
        let position = features[8] & 7;
        let accent = features[9] & 7;
        let final_word = features[9] >> 3 == 4;
        let rising = features[2] == 1;
        let mut cost = 0.0;
        if (position == 0) != self.initial || (position == 4) != self.last {
            cost += 0.045;
        }
        if final_word != self.final_word {
            cost += if vowel { 0.12 } else { 0.045 };
        }
        if vowel {
            if self.stressed != (accent != 0) {
                cost += 0.21;
            }
            if self.stressed && self.final_word && accent != 6 {
                cost += 0.11;
            }
            if self.rising != rising {
                cost += if self.stressed { 0.26 } else { 0.08 };
            }
        }
        cost
    }
}

struct Target {
    phone: u8,
    context: [u8; 4],
    pitch: f32,
    duration: f32,
    voiced: bool,
    vowel: bool,
    prosody: Prosody,
}

impl Target {
    fn cost(&self, db: &UnitDb, rec: Rec, left: bool) -> f32 {
        let f = rec.rec10;
        let [prev2, prev, next, next2] = self.context;
        let (near, far, outer) = if left {
            (prev != f[4], next != f[6], prev2 != f[3])
        } else {
            (next != f[6], prev != f[4], next2 != f[7])
        };
        let duration_error = ((f[1] as f32 - self.duration) / 50.0).abs();
        let pitch_error = if self.voiced && f[5] != 0 {
            let weight = if self.prosody.final_word && self.prosody.stressed {
                0.103
            } else {
                0.079
            };
            ((f[5] as f32 - self.pitch) * weight).powi(2).min(1.55)
        } else if self.vowel {
            0.55
        } else {
            0.0
        };
        let context_cost = match db.context_cost(self.phone, left, [prev, next, prev2, next2], &rec)
        {
            Some(distance) => (distance as f32 * 0.0016).min(1.5),
            None => {
                if near {
                    0.65
                } else if far {
                    0.08
                } else if outer {
                    0.06
                } else {
                    0.0
                }
            }
        };
        0.5 * (duration_error.min(1.0).powi(2) + 0.20 * duration_error)
            + pitch_error
            + context_cost
            + self.prosody.cost(&f, self.vowel)
    }
}

// A target-only shortlist can discard the only right half recorded with
// a surviving left half. Score these continuations before pruning the
// combined path, with at most one extra candidate per previous state.
fn shortlist(candidates: &mut Vec<(Rec, f32)>, previous: &[State]) {
    if candidates.len() <= WIDTH {
        return;
    }
    let by_target =
        |a: &(Rec, f32), b: &(Rec, f32)| a.1.total_cmp(&b.1).then(a.0.cid.cmp(&b.0.cid));
    candidates.select_nth_unstable_by(WIDTH, by_target);
    if previous.is_empty() {
        candidates.truncate(WIDTH);
        return;
    }
    let mut ends = [0; WIDTH];
    let mut count = 0;
    for state in previous {
        if let Some(end) = state.unit.unbroken_end() {
            ends[count] = end;
            count += 1;
        }
    }
    let ends = &mut ends[..count];
    ends.sort_unstable();
    let mut extra = [None; WIDTH];
    for &candidate in &candidates[WIDTH..] {
        let rec = candidate.0;
        let i = ends.partition_point(|&end| end < rec.start.saturating_sub(3));
        if let Some(&end) = ends.get(i) {
            if rec.follows(Some(end))
                && extra[i].is_none_or(|old| by_target(&candidate, &old).is_lt())
            {
                extra[i] = Some(candidate);
            }
        }
    }
    candidates.truncate(WIDTH);
    candidates.extend(extra.into_iter().flatten());
}

pub(crate) fn select(
    db: &UnitDb,
    phones: &[u8],
    durations: &[f64],
    prosody: &[Prosody],
    cancel: Option<&AtomicBool>,
) -> Option<Vec<HalfChoice>> {
    let tables = db.join_tables()?;
    let mut ids = Vec::new();
    let mut candidates = Vec::new();
    let mut rows: Vec<Vec<State>> = Vec::with_capacity(durations.len() * 2);
    let at = |i| context(phones.get(i).copied().unwrap_or(b'#'));
    for (i, &duration) in durations.iter().enumerate() {
        let current = phones[i + 1];
        let target = Target {
            phone: at(i + 1),
            context: [
                i.checked_sub(1).map_or_else(|| context(b'#'), at),
                at(i),
                at(i + 2),
                at(i + 3),
            ],
            pitch: 25.0 * prosody[i].pitch.ln(),
            prosody: prosody[i],
            duration: 50.0 * (duration as f32).ln() - 211.0,
            voiced: is_voiced_raw(current as char),
            vowel: is_vowel_raw(current as char),
        };
        for left in [true, false] {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return None;
            }
            // A phrase ending often needs a pitch outside the range covered
            // by exact triphones. Keep the neighbour at the outer edge and
            // let the context cost rank the alternatives on the inner edge.
            let expand = target.voiced
                && (target.prosody.rising
                    || (target.prosody.final_syllable && target.prosody.stressed));
            let before = if expand && !left { 0 } else { phones[i] };
            let after = if expand && left { 0 } else { phones[i + 2] };
            db.lookup_into(current, before, after, left, &mut ids);
            candidates.clear();
            for (index, &id) in ids.iter().enumerate() {
                if index % 256 == 255 && cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return None;
                }
                let unit = db.rec(id);
                let mut cost = target.cost(db, unit, left);
                // In a voiced fricative the vowel transition identifies
                // the consonant. A duration match before a different vowel
                // can leave a short, stop-like attack at a word boundary.
                if current == b'v' && target.prosody.initial && matches!(phones[i + 2], b'I' | b'y')
                {
                    if unit.rec10[6] != target.context[2] {
                        cost += if left { 0.35 } else { 1.1 };
                    }
                    if phones[i] == b'#' && unit.rec10[4] != target.context[1] {
                        cost += 0.55;
                    }
                }
                if matches!(current, b'I' | b'y') && phones[i] == b'v' {
                    if left && unit.rec10[4] != target.context[1] {
                        cost += 0.95;
                    }
                    if !left && unit.dur < 170 {
                        cost += 0.40;
                    }
                }
                candidates.push((unit, cost));
            }
            if candidates.is_empty() {
                return None;
            }
            shortlist(
                &mut candidates,
                rows.last().map(Vec::as_slice).unwrap_or_default(),
            );
            let mut row = Vec::with_capacity(candidates.len());
            let both_voiced = target.voiced && (!left || is_voiced_raw(phones[i] as char));
            for &(unit, cost) in &candidates {
                let mut state = State {
                    unit,
                    cost,
                    parent: 0,
                    edges: db.edges(unit.cid)?,
                };
                if let Some(prev) = rows.last() {
                    let mut best = f32::INFINITY;
                    for (index, earlier) in prev.iter().enumerate() {
                        if earlier.cost >= best {
                            continue;
                        }
                        let mut score =
                            earlier.cost + transition(&tables, earlier, &state, both_voiced);
                        if !left {
                            if target.vowel && !consecutive(earlier.unit, unit) {
                                score += 0.075;
                            }
                            let actual = (earlier.unit.dur + unit.dur) as f32;
                            let error = (actual / duration as f32 - 1.0).abs();
                            score += 1.10 * error + 0.5 * error * error;
                        }
                        if score < best {
                            best = score;
                            state.parent = index;
                        }
                    }
                    state.cost += best;
                }
                row.push(state);
            }
            if row.len() > WIDTH {
                row.select_nth_unstable_by(WIDTH, |a, b| {
                    a.cost.total_cmp(&b.cost).then(a.unit.cid.cmp(&b.unit.cid))
                });
                row.truncate(WIDTH);
            }
            rows.push(row);
        }
    }
    let mut index = rows
        .last()?
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| a.cost.total_cmp(&b.cost))?
        .0;
    let mut path = Vec::with_capacity(durations.len());
    for pair in rows.chunks_exact(2).rev() {
        let r = pair[1][index];
        let l = pair[0][r.parent];
        index = l.parent;
        path.push(HalfChoice {
            cid_l: l.unit.cid,
            cid_r: r.unit.cid,
            dur_l: l.unit.dur,
            dur_r: r.unit.dur,
            paired: consecutive(l.unit, r.unit),
        });
    }
    path.reverse();
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_units_must_share_an_unbroken_recording() {
        let rec = Rec {
            cid: 0,
            start: 10,
            dur: 230,
            flag: 0,
            rec10: [0; 10],
        };
        let next = Rec {
            cid: 1,
            start: 240,
            ..rec
        };
        assert!(consecutive(rec, next));
        assert!(!consecutive(Rec { flag: 1, ..rec }, next));
        for start in 237..=243 {
            assert!(consecutive(rec, Rec { start, ..next }));
        }
        for start in [236, 244] {
            assert!(!consecutive(rec, Rec { start, ..next }));
        }
        assert!(!consecutive(
            rec,
            Rec {
                start: 237,
                dur: 3,
                ..next
            }
        ));
        assert!(!consecutive(rec, Rec { dur: 0, ..next }));
    }

    #[test]
    fn shortlist_retains_the_original_half_until_join_scoring() {
        let unit = Rec {
            cid: 0,
            start: 20,
            dur: 230,
            flag: 0,
            rec10: [0; 10],
        };
        let mut previous = State {
            unit,
            cost: 0.0,
            parent: 0,
            edges: Edges::default(),
        };
        let run = |state: State| {
            let mut candidates: Vec<_> = (1..=WIDTH as u32)
                .map(|cid| {
                    (
                        Rec {
                            cid,
                            start: 1000 + cid * 230,
                            ..unit
                        },
                        0.1,
                    )
                })
                .collect();
            candidates.push((
                Rec {
                    cid: 40,
                    start: 250,
                    ..unit
                },
                0.2,
            ));
            shortlist(&mut candidates, &[state]);
            candidates
        };
        assert_eq!(run(previous).len(), WIDTH + 1);
        assert!(run(previous).iter().any(|(r, _)| r.cid == 40));
        previous.unit.flag = 1;
        assert_eq!(run(previous).len(), WIDTH);
    }

    #[test]
    fn whole_names_require_a_contiguous_match_with_both_boundaries() {
        let Some(dir) = std::env::var_os("ZARYA_TEST_PACK") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let db = UnitDb::load(&dir.join("unitdb.dat")).unwrap();
        let stopped = AtomicBool::new(true);
        assert!(recording(&db, b"#Bi#", &[800.0, 1700.0], Some(&stopped)).is_none());
        assert!(recording(&db, b"#Bi#", &[800.0], None).is_none());
        assert!(recording(&db, b"pBi#", &[800.0, 1700.0], None).is_none());
        assert!(recording(&db, b"#Bir", &[800.0, 1700.0], None).is_none());
        if db.join_tables().is_none() || dir.file_name().and_then(|n| n.to_str()) != Some("sonya") {
            return;
        }
        for name in ["#Bi#", "#pE#", "#Er#", "#noL#", "#PAT#"] {
            let durations = vec![1200.0; name.len() - 2];
            let span = recording(&db, name.as_bytes(), &durations, None).expect(name);
            assert_eq!(span.ends.len(), durations.len());
            assert!(span.start < span.ends[0]);
            assert!(span.ends.windows(2).all(|a| a[0] < a[1]));
        }
        let mut ids = Vec::new();
        assert!(initial_release(&db, b'Q', b'A', 740, &mut ids).is_some());
        assert!(initial_release(&db, b'Q', b'A', 1, &mut ids).is_none());
        // The pack has matching halves, but no complete utterance.
        assert!(recording(&db, b"#EL#", &[900.0, 900.0], None).is_none());
    }

    #[test]
    fn initial_v_and_its_vowel_keep_the_voiced_transition() {
        let Some(dir) = std::env::var_os("ZARYA_TEST_PACK") else {
            return;
        };
        let db = UnitDb::load(&std::path::PathBuf::from(dir).join("unitdb.dat")).unwrap();
        if db.join_tables().is_none() {
            return;
        }
        let phones = b"#vIp^lNeN$k^mandI#";
        let n = phones.len() - 2;
        let mut plan = vec![
            Prosody {
                pitch: 210.0,
                ..Default::default()
            };
            n
        ];
        plan[0].initial = true;
        let mut durations = vec![740.0; n];
        durations[0] = 920.0;
        let path = select(&db, phones, &durations, &plan, None).unwrap();
        assert_eq!(db.rec(path[0].cid_r).rec10[6], context(b'I'));
        assert_eq!(db.rec(path[1].cid_l).rec10[4], context(b'v'));
    }

    #[test]
    fn extended_pack_selects_a_repeatable_path_and_obeys_cancellation() {
        let Some(dir) = std::env::var_os("ZARYA_TEST_PACK") else {
            return;
        };
        let db = UnitDb::load(&std::path::PathBuf::from(dir).join("unitdb.dat")).unwrap();
        if db.join_tables().is_none() {
            return;
        }
        let phones = b"#vyB$R$T$papkJ#";
        let n = phones.len() - 2;
        let duration = vec![740.0; n];
        let plan = vec![
            Prosody {
                pitch: 215.0,
                ..Default::default()
            };
            n
        ];
        let stopped = AtomicBool::new(false);
        let run = || select(&db, phones, &duration, &plan, Some(&stopped));
        let path = run().unwrap();
        assert_eq!(path.len(), n);
        for (one, two) in path.iter().zip(run().unwrap()) {
            assert_eq!((one.cid_l, one.cid_r), (two.cid_l, two.cid_r));
            assert_eq!(
                one.paired,
                consecutive(db.rec(one.cid_l), db.rec(one.cid_r))
            );
            assert!(one.dur_l > 0 && one.dur_r > 0);
        }
        stopped.store(true, Ordering::Relaxed);
        assert!(run().is_none());
    }
}
