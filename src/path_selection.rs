//! Bounded Viterbi search over the two half-unit lists of each phone.
//! All scoring uses the in-memory index. Only the winning path needs PCM.
use crate::g2p::RAW_PHONE_ALPHABET;
use crate::selector::{is_voiced_raw, is_vowel_raw, HalfChoice};
use crate::unitdb::{Edges, JoinTables, Rec, UnitDb};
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
    left.flag == 0 && left.start + left.dur == right.start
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
                let cost = target.cost(db, unit, left);
                candidates.push((unit, cost));
            }
            if candidates.is_empty() {
                return None;
            }
            if candidates.len() > WIDTH {
                candidates.select_nth_unstable_by(WIDTH, |a, b| {
                    a.1.total_cmp(&b.1).then(a.0.cid.cmp(&b.0.cid))
                });
                candidates.truncate(WIDTH);
            }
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
        assert!(!consecutive(rec, Rec { start: 241, ..next }));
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
