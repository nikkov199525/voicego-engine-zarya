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

// A long dental stop is a single closure followed by a burst. Joining a
// closure and an unrelated release can leave only frication in вводить
// текст. Allow a split if the voice has no suitable complete stop.
fn split_stop_cost(phone: u8, long: bool, closure: Rec, release: Rec) -> f32 {
    if long && matches!(phone, b't' | b'T' | b'd' | b'D') && !consecutive(closure, release) {
        1.0
    } else {
        0.0
    }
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

// At a voiced join an absent pitch track is a stronger warning than a
// large interval. Saturate the interval cost so it cannot make a gap in
// voicing preferable to a pitch change, especially in a question.
fn edge_pitch_cost(a: u8, b: u8, voiced: bool) -> f32 {
    if a.min(b) < 21 {
        return if voiced { 0.94 } else { 0.0 };
    }
    let step = a.abs_diff(b) as f32;
    0.26 * step / (step + 4.0)
}

// Preserve the run of adjacent units where a short vowel or a final
// syllable would otherwise acquire an extra pitch reset. A cut inside
// a stop closure is cheaper than separating the burst from its vowel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Join {
    Normal,
    InitialStop,
    ReducedVowel,
    AfterVowel,
    Ending,
}

impl Join {
    fn choose(phones: &[u8], plan: &[Prosody], i: usize, left: bool) -> Self {
        let p = plan[i];
        let Some(syllable) = p.syllable else {
            return Self::Normal;
        };
        if i <= 2
            && plan
                .get(1)
                .is_some_and(|p| !p.stressed && p.syllable.is_some())
            && matches!(phones, [b'#', b'd' | b'b' | b'g', b'@', ..])
        {
            return match (i, left) {
                (0, _) => Self::InitialStop,
                (1, _) => Self::ReducedVowel,
                (2, true) => Self::AfterVowel,
                _ => Self::Normal,
            };
        }
        if !p.final_word || !is_voiced_raw(phones[i + 1] as char) {
            return Self::Normal;
        }
        // In меню? the rise can peak on the nasal. Let the recording
        // supply the rest of the curve, including a falling vowel.
        let open = p.final_syllable
            && syllable.accented
            && ((p.rising && is_vowel_raw(phones[plan.len()] as char))
                || matches!(phones, [.., b'N' | b'L', b'U', b'#']));
        // In -ение the stressed vowel can flow into both halves of
        // the nasal. After a cluster retain the onset of the vowel.
        let contracted = !p.rising
            && plan[plan.len() - 1].lengthened
            && matches!(phones, [.., b'e' | b'E', b'N', b'$', b'#'])
            && match plan.len() - i {
                1 | 2 => true,
                3 => i >= 2 && is_vowel_raw(phones[i - 1] as char),
                _ => false,
            };
        if (!open && !contracted) || (left && p.rising && !p.last) {
            Self::Normal
        } else {
            Self::Ending
        }
    }

    fn splice_cost(self, a: u8, b: u8, distance: f32, voiced: bool, left: bool) -> f32 {
        let cut = match self {
            Self::Normal => {
                let scale = if voiced { 1.0 } else { 0.65 };
                let spectral = if distance < 60.0 { 0.001 } else { 0.010 };
                return 0.21
                    + scale * (edge_pitch_cost(a, b, voiced) + spectral * distance.min(230.0));
            }
            Self::InitialStop => 0.13,
            _ if left => 1.20,
            _ => 0.40,
        };
        let step = if a.min(b) >= 21 {
            0.11 * f32::from(a.abs_diff(b))
        } else if voiced {
            1.5
        } else {
            0.0
        };
        cut + step + 0.016 * distance + if distance >= 60.0 { 2.0 } else { 0.0 }
    }
}

fn transition(
    tables: &JoinTables<'_>,
    left: &State,
    right: &State,
    both_voiced: bool,
    join: Join,
    left_half: bool,
) -> f32 {
    if consecutive(left.unit, right.unit) {
        return 0.0;
    }
    join.splice_cost(
        left.edges.pitch[1],
        right.edges.pitch[0],
        tables.distance(&left.edges, &right.edges) as f32,
        both_voiced,
        left_half,
    )
}

/// Position labels used by the acoustic index. These describe the
/// recording and never insert a pause or a new sound into the text.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Syllable {
    pub accented: bool,
    position: u8,
    word: u8,
    phone: u8,
    accent: u8,
}

// Assign a single intervocalic consonant to the following vowel. Allow
// common onset clusters, but keep a sonorant, the first of two stops,
// or the closing part of a geminate with the preceding syllable.
fn onset(phones: &[char], previous: usize, vowel: usize) -> usize {
    let mut start = vowel;
    if start > previous + 1 {
        start -= 1;
    }
    while start > previous + 1 {
        let c = phones[start - 1].to_ascii_lowercase();
        let next = phones[start].to_ascii_lowercase();
        if c == next {
            break;
        }
        let cluster = match c {
            's' | 'w' | 'z' | 'f' | 'v' | 'x' => true,
            'k' | 'g' | 'p' | 'b' => matches!(next, 'r' | 'l' | 'n' | 'j'),
            't' | 'd' => matches!(next, 'r' | 'v' | 'j'),
            'm' | 'n' => next == 'j',
            _ => false,
        };
        if !cluster {
            break;
        }
        start -= 1;
    }
    start
}

/// Keep the accent of a vowel on its consonants during selection. The pitch
/// plan itself stays attached to the vowel. Never cross a word boundary.
pub(crate) fn label_syllables(
    phones: &[char],
    english: &[bool],
    plan: &mut [Prosody],
    starts: bool,
    ends: bool,
) {
    let n = phones.len();
    let mut begin = 0;
    let mut first_accent = true;
    let mut syllables = Vec::new();
    for end in 1..=n {
        if end != n && !plan[end - 1].last {
            continue;
        }
        if english[begin..end].contains(&true) {
            first_accent &= !plan[begin..end].iter().any(|p| p.stressed);
            begin = end;
            continue;
        }
        let initial_word = begin == 0 && starts;
        let terminal = end == n && ends;
        let final_word = terminal && plan[end - 1].final_word;
        let word = if final_word {
            4
        } else if terminal {
            2
        } else if initial_word {
            3
        } else {
            1
        };
        syllables.clear();
        let mut previous = None;
        for i in begin..end {
            if is_vowel_raw(phones[i]) {
                let left = previous.map_or(begin, |v| onset(phones, v, i));
                syllables.push((left, i));
                previous = Some(i);
            }
        }
        let last_accent = syllables.iter().rposition(|&(_, v)| plan[v].stressed);
        for (k, &(left, nucleus)) in syllables.iter().enumerate() {
            let right = syllables.get(k + 1).map_or(end, |p| p.0);
            let first = left == begin;
            let last = right == end;
            let position = match (initial_word && first, terminal && last) {
                (true, true) => 2,
                (true, false) => 0,
                (false, true) => {
                    if final_word {
                        3
                    } else {
                        1
                    }
                }
                _ if last => 6,
                _ if first => 4,
                _ => 5,
            };
            let accented = plan[nucleus].stressed;
            let accent = if !accented {
                0
            } else if final_word {
                6
            } else if terminal {
                5
            } else if first_accent {
                3
            } else {
                2
            };
            first_accent &= !accented;
            // The nucleus and its voiced neighbours share a pitch target.
            // A continuation before a pause stays above a sentence ending.
            // Blend with the phrase curve to retain a gradual rise and fall.
            let tone = plan[nucleus];
            let previous_accent = k > 0 && plan[syllables[k - 1].1].stressed;
            let question = final_word && tone.rising;
            let lead = last_accent.is_some_and(|s| k < s);
            let anchor = if question {
                // In a question the melody belongs to the whole final
                // word. Its approach depends on how many vowels remain.
                if accented {
                    if last {
                        289.0
                    } else {
                        303.0
                    }
                } else if last {
                    202.0
                } else if k + 2 == syllables.len() {
                    245.0
                } else {
                    279.0
                }
            } else if final_word {
                if first && initial_word && accented {
                    205.0
                } else if last {
                    165.0
                } else if accented {
                    180.0
                } else {
                    202.0
                }
            } else if terminal {
                if accented {
                    235.0
                } else {
                    215.0
                }
            } else if accent == 3 {
                248.0
            } else {
                218.0
            };
            for (j, p) in plan[left..right].iter_mut().enumerate() {
                if question {
                    // Carry the peak through a sonorant after the accent.
                    // Give the weak vowel its own falling release.
                    let carry = previous_accent
                        && left + j < nucleus
                        && matches!(
                            phones[left + j],
                            'r' | 'R' | 'l' | 'L' | 'm' | 'M' | 'n' | 'N' | 'j'
                        );
                    p.pitch = if carry {
                        310.0
                    } else if lead {
                        p.pitch * 0.2 + anchor * 0.8
                    } else {
                        anchor
                    };
                } else if !(initial_word && final_word && syllables.len() <= 2) {
                    p.pitch += (anchor - p.pitch) * 0.6;
                }
                let phone = if p.initial {
                    0
                } else if p.last {
                    4
                } else if j == 0 {
                    1
                } else if left + j + 1 == right {
                    3
                } else {
                    2
                };
                p.final_syllable = final_word && last;
                p.syllable = Some(Syllable {
                    accented,
                    position,
                    word,
                    phone,
                    accent,
                });
            }
        }
        begin = end;
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Prosody {
    pub syllable: Option<Syllable>,
    pub lengthened: bool,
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
        let word = (features[9] >> 3) & 7;
        let final_word = word == 4;
        let rising = features[2] == 1;
        // Preserve the long realization of collapsed geminates and
        // adjacent weak vowel pairs without changing the phone sequence.
        let mut cost = if self.lengthened == (features[0] == 1) {
            0.0
        } else if self.lengthened {
            0.18
        } else {
            0.045
        };
        if (position == 0) != self.initial || (position == 4) != self.last {
            cost += 0.045;
        }
        if final_word != self.final_word {
            cost += if vowel { 0.12 } else { 0.045 };
        }
        if let Some(syllable) = self.syllable {
            // The low three bits locate the phone, the next three locate
            // the syllable, and the high bits carry its prominence.
            let place = (features[8] >> 3) & 7;
            let strong = features[8] >> 6 == 3;
            if place != syllable.position {
                cost += if vowel { 0.055 } else { 0.035 };
            }
            if position != syllable.phone && !self.initial && !self.last {
                cost += 0.035;
            }
            if word != syllable.word && final_word == self.final_word {
                cost += 0.035;
            }
            if !vowel && syllable.accented != (accent != 0) {
                cost += 0.095;
            }
            if syllable.accented && !strong && accent != 0 {
                cost += 0.06;
            }
            if syllable.accented && strong && accent != syllable.accent && !self.final_word {
                cost += 0.045;
            }
            if !vowel && self.rising != rising && self.final_word {
                cost += 0.38;
            }
        }
        if vowel {
            if self.stressed != (accent != 0) {
                cost += 0.21;
            }
            if self.stressed && self.final_word && accent != 6 {
                cost += 0.11;
            }
            if self.rising != rising {
                cost += if self.rising && self.syllable.is_some() {
                    0.59
                } else if self.stressed {
                    0.26
                } else {
                    0.08
                };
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
    timing_weight: f32,
    voiced: bool,
    vowel: bool,
    prosody: Prosody,
}

impl Target {
    // The middle of a vowel is particularly sensitive to a pitch reset.
    // Score the external contour separately from continuity at the splice.
    fn vowel_cost(&self, first: &State, second: &State) -> f32 {
        let [onset, before] = first.edges.pitch;
        let [after, release] = second.edges.pitch;
        let continuous = consecutive(first.unit, second.unit);
        let mut cost = if continuous {
            0.0
        } else if before.min(after) < 21 {
            0.48
        } else {
            let gap = before.abs_diff(after) as f32;
            0.075 + (0.009 * gap * gap).min(0.55)
        };
        if self.prosody.rising && self.prosody.stressed && onset.min(release) >= 21 {
            let change = f32::from(release) - f32::from(onset);
            let desired = if self.prosody.syllable.is_some() {
                5.0
            } else {
                7.0
            };
            let error = (change - desired).abs();
            cost += (0.012 * error * error).min(0.72);
            if self.prosody.final_word && self.prosody.syllable.is_some() {
                // A rising interval can still end below the intended
                // register. Leave room for the following voiced release.
                cost += 0.06 * (self.pitch + 2.0 - f32::from(release)).clamp(0.0, 5.0);
            }
        }
        cost
    }

    // The target scores still rank recordings within a continuous run.
    // Avoid rejecting an intact transition for a small timing difference.
    fn joined_cost(&self, rec: Rec, cost: f32, join: Join, left: bool) -> f32 {
        let f = rec.rec10;
        if join != Join::Ending {
            let mut score = 0.30 * cost;
            if f[0] == 1 && !self.prosody.lengthened {
                score += 1.2;
            }
            if join == Join::InitialStop && left {
                score += ((f32::from(f[1]) - 115.0) / 27.0).powi(2);
            }
            if join == Join::ReducedVowel && (f[4] != self.context[1] || f[6] != self.context[2]) {
                score += 0.70;
            }
            score
        } else if self.prosody.rising {
            0.22 * cost + if f[2] == 1 { 0.0 } else { 1.70 }
        } else {
            0.30 * cost + if f[2] == 1 { 0.85 } else { 0.0 }
        }
    }

    // A reduced ending carries the transition out of the stressed
    // vowel even when there is a soft nasal between the two vowels.
    fn release_cost(&self, f: &[u8; 10], left: bool) -> f32 {
        if self.prosody.syllable.is_none() {
            return 0.0;
        }
        let [prev2, prev, next, next2] = self.context;
        if !self.prosody.rising {
            if !self.prosody.final_word {
                return 0.0;
            }
            if self.vowel
                && self.prosody.last
                && self.prosody.lengthened
                && !self.prosody.stressed
                && f[3] != prev2
            {
                return if left { 0.58 } else { 0.19 };
            }
            if self.prosody.final_syllable
                && self.phone == context(b'N')
                && next == context(b'$')
                && next2 == context(b'#')
            {
                return (if f[7] != next2 { 0.22 } else { 0.0 })
                    + (if f[4] != prev { 0.34 } else { 0.0 });
            }
            return 0.0;
        }
        // In a question match the approach on the left and a genuine
        // word-final release on the right.
        if !self.vowel || self.prosody.stressed {
            return 0.0;
        }
        if !self.prosody.last {
            return if f[4] != prev || f[6] != next {
                0.30
            } else {
                0.0
            };
        }
        let terminal = (f[9] >> 3) & 7 == 4;
        if left {
            if self.prosody.lengthened && (f[3] != prev2 || !terminal) {
                return 0.53;
            }
        } else if f[8] & 7 != 4 || f[2] != 1 {
            return 0.82;
        } else if !terminal {
            return 0.4;
        }
        0.0
    }

    fn cost(&self, db: &UnitDb, rec: Rec, left: bool) -> f32 {
        let f = rec.rec10;
        let [prev2, prev, next, next2] = self.context;
        let (near, far, outer) = if left {
            (prev != f[4], next != f[6], prev2 != f[3])
        } else {
            (next != f[6], prev != f[4], next2 != f[7])
        };
        let duration_error = ((f[1] as f32 - self.duration) / 50.0).abs() * self.timing_weight;
        let pitch_error = if self.voiced && f[5] != 0 {
            let weight = if self.prosody.rising {
                // Question recordings span a wider range. Keep more of
                // them in contention until both joins have been evaluated.
                0.070
            } else if self.prosody.final_word && self.prosody.stressed {
                0.103
            } else if self.prosody.syllable.is_some_and(|s| s.word == 2) {
                0.066
            } else {
                0.079
            };
            let pitch = if self.prosody.syllable.is_some()
                && self.vowel
                && self.prosody.rising
                && self.prosody.last
                && self.prosody.lengthened
                && !self.prosody.stressed
            {
                self.pitch - 4.0
            } else if self.vowel && self.prosody.rising && self.prosody.stressed {
                // Begin the rise in the first half and let it peak at the
                // release. The two halves have independent pitch labels.
                if self.prosody.syllable.is_some() {
                    self.pitch + if left { -1.0 } else { 2.0 }
                } else {
                    self.pitch + if left { -3.0 } else { 1.0 }
                }
            } else {
                self.pitch
            };
            ((f[5] as f32 - pitch) * weight).powi(2).min(1.55)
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
            + self.release_cost(&f, left)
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
        let phone = at(i + 1);
        // A reduced vowel between two soft sonorants (времени,
        // меню) carries a brief transition instead of a separate beat.
        let soft_sonorant = |c| matches!(c, b'N' | b'M' | b'L' | b'R');
        let duration = if prosody[i].rising
            && prosody[i].syllable.is_some()
            && current == b'$'
            && !prosody[i].last
            && !prosody[i].initial
            && !prosody[i].lengthened
            && soft_sonorant(phones[i])
            && soft_sonorant(phones[i + 2])
        {
            duration.min(400.0)
        } else {
            duration
        };
        let (duration, timing_weight) = if prosody[i].syllable.is_some() {
            db.timing.target(
                phone,
                phones[i],
                phones[i + 2],
                prosody[i].lengthened,
                duration as f32,
            )
        } else {
            (duration as f32, 1.0)
        };
        let target = Target {
            phone,
            context: [
                i.checked_sub(1).map_or_else(|| context(b'#'), at),
                at(i),
                at(i + 2),
                at(i + 3),
            ],
            pitch: 25.0 * prosody[i].pitch.ln(),
            prosody: prosody[i],
            duration: 50.0 * duration.ln() - 211.0,
            timing_weight,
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
                    || (target.prosody.final_syllable
                        && (target.prosody.stressed
                            || target.prosody.syllable.is_some_and(|s| s.position == 3))));
            let before = if expand && !left { 0 } else { phones[i] };
            let after = if expand && left { 0 } else { phones[i + 2] };
            db.lookup_into(current, before, after, left, &mut ids);
            // A sparse triphone list can include backoff recordings. When
            // there are enough matches, keep the actual outer neighbour.
            let expected = if left {
                target.context[1]
            } else {
                target.context[2]
            };
            let edge = if left { 4 } else { 6 };
            let join = Join::choose(phones, prosody, i, left);
            let mut matching = 0;
            candidates.clear();
            for (index, &id) in ids.iter().enumerate() {
                if index % 256 == 255 && cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return None;
                }
                let unit = db.rec(id);
                matching += usize::from(unit.rec10[edge] == expected);
                let mut cost = target.cost(db, unit, left);
                if join != Join::Normal {
                    cost = target.joined_cost(unit, cost, join, left);
                }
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
            if matching > WIDTH {
                candidates.retain(|(unit, _)| unit.rec10[edge] == expected);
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
                        let mut score = earlier.cost
                            + transition(&tables, earlier, &state, both_voiced, join, left);
                        if !left {
                            if target.vowel {
                                if join == Join::Normal {
                                    score += target.vowel_cost(earlier, &state);
                                }
                            } else {
                                score += split_stop_cost(
                                    current,
                                    target.prosody.lengthened,
                                    earlier.unit,
                                    unit,
                                );
                            }
                            let actual = (earlier.unit.dur + unit.dur) as f32;
                            let error = (actual / duration - 1.0).abs() * timing_weight.sqrt();
                            score += if join == Join::Normal {
                                1.10 * error + 0.5 * error * error
                            } else {
                                0.10 * error + 0.15 * error * error
                            };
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
    fn cuts_across_connected_phones_favor_a_matched_voiced_edge() {
        let join = Join::Ending;
        let smooth = join.splice_cost(142, 141, 24.0, true, true);
        assert!(smooth < join.splice_cost(142, 138, 24.0, true, true));
        assert!(smooth < join.splice_cost(142, 141, 68.0, true, true));
        assert!(smooth < join.splice_cost(142, 0, 0.0, true, true));
        assert!(smooth > join.splice_cost(142, 141, 24.0, true, false));
        assert!(smooth > Join::InitialStop.splice_cost(142, 141, 24.0, true, false));
    }

    #[test]
    fn release_join_requires_a_terminal_russian_syllable() {
        let mut plan = vec![Prosody::default(); 4];
        for p in &mut plan[2..] {
            p.syllable = Some(Syllable {
                accented: true,
                ..Syllable::default()
            });
            p.final_word = true;
            p.final_syllable = true;
            p.rising = true;
        }
        plan[3].last = true;
        let phones = b"#M$NU#";
        assert_eq!(Join::choose(phones, &plan, 2, true), Join::Normal);
        assert_eq!(Join::choose(phones, &plan, 2, false), Join::Ending);
        assert_eq!(Join::choose(phones, &plan, 3, true), Join::Ending);
        plan[3].final_word = false;
        assert_eq!(Join::choose(phones, &plan, 3, true), Join::Normal);
        plan[3].final_word = true;
        plan[3].syllable = None;
        assert_eq!(Join::choose(phones, &plan, 3, true), Join::Normal);
    }

    #[test]
    fn selection_tracks_russian_syllables_and_word_breaks() {
        for (text, accent, expected) in [
            ("knopk@", 2, "++++--"),
            ("vIp^lNeN$", 6, "-----++--"),
            ("C$ntIzat@r@", 6, "-----++----"),
            ("zdrastvJjT$", 3, "++++-------"),
            ("s^xr^NiT", 6, "-----+++"),
        ] {
            let phones: Vec<_> = text.chars().collect();
            let n = phones.len();
            let mut plan = vec![
                Prosody {
                    final_word: true,
                    ..Default::default()
                };
                n
            ];
            plan[accent].stressed = true;
            plan[0].initial = true;
            plan[n - 1].last = true;
            label_syllables(&phones, &vec![false; n], &mut plan, true, true);
            let labels: String = plan
                .iter()
                .map(|p| {
                    if p.syllable.unwrap().accented {
                        '+'
                    } else {
                        '-'
                    }
                })
                .collect();
            assert_eq!(labels, expected, "{text}");
            assert_eq!(plan[accent].syllable.unwrap().accent, 6);
            assert_eq!(plan.iter().filter(|p| p.stressed).count(), 1);
        }
        let mut plan = vec![Prosody::default(); 5];
        plan[0].stressed = true;
        plan[1].last = true;
        plan[2].initial = true;
        plan[3].stressed = true;
        plan[4].last = true;
        label_syllables(
            &['o', 'n', 't', 'u', 't'],
            &[false; 5],
            &mut plan,
            true,
            true,
        );
        assert_eq!(plan[1].syllable.unwrap().accent, 3);
        assert_eq!(plan[2].syllable.unwrap().accent, 5);
        assert_eq!(plan[2].syllable.unwrap().position, 1);
        let mut mixed = vec![Prosody::default(); 4];
        mixed[1].last = true;
        label_syllables(
            &['R', 'i', 'p', 'a'],
            &[true, true, false, false],
            &mut mixed,
            true,
            true,
        );
        assert!(mixed[0].syllable.is_none() && mixed[1].syllable.is_none());
        assert!(mixed[2].syllable.is_some());
    }

    #[test]
    fn question_tail_matches_the_approach_and_release_independently() {
        let mut target = Target {
            phone: context(b'$'),
            context: [context(b'e'), context(b'N'), context(b'#'), context(b'#')],
            pitch: 133.0,
            duration: 146.0,
            timing_weight: 1.0,
            voiced: true,
            vowel: true,
            prosody: Prosody {
                syllable: Some(Syllable::default()),
                lengthened: true,
                rising: true,
                last: true,
                final_word: true,
                ..Prosody::default()
            },
        };
        let mut record = [0; 10];
        record[2] = 1;
        record[3] = context(b'e');
        record[8] = 4;
        record[9] = 4 << 3;
        assert_eq!(target.release_cost(&record, true), 0.0);
        assert_eq!(target.release_cost(&record, false), 0.0);
        record[3] = context(b'a');
        assert!(target.release_cost(&record, true) > 0.0);
        assert_eq!(target.release_cost(&record, false), 0.0);
        record[3] = context(b'e');
        record[2] = 2;
        assert_eq!(target.release_cost(&record, true), 0.0);
        assert!(target.release_cost(&record, false) > 0.0);
        target.prosody.rising = false;
        assert_eq!(target.release_cost(&record, false), 0.0);
    }

    #[test]
    fn question_vowel_prefers_a_rise_without_a_midpoint_pitch_jump() {
        let state = |start, pitch| State {
            unit: Rec {
                cid: 0,
                start,
                dur: 300,
                flag: 0,
                rec10: [0; 10],
            },
            cost: 0.0,
            parent: 0,
            edges: Edges {
                pitch,
                ..Edges::default()
            },
        };
        let target = Target {
            phone: context(b'e'),
            context: [0; 4],
            pitch: 143.0,
            duration: 130.0,
            timing_weight: 1.0,
            voiced: true,
            vowel: true,
            prosody: Prosody {
                rising: true,
                stressed: true,
                ..Default::default()
            },
        };
        let first = state(0, [139, 143]);
        let smooth = target.vowel_cost(&first, &state(700, [143, 146]));
        for pitch in [[143, 137], [132, 146], [0, 146]] {
            assert!(target.vowel_cost(&first, &state(700, pitch)) > smooth);
        }
        assert!(edge_pitch_cost(138, 0, true) > edge_pitch_cost(130, 150, true));
        assert_eq!(edge_pitch_cost(138, 0, false), 0.0);
    }

    #[test]
    fn lengthened_stops_prefer_a_single_closure_and_release() {
        let closure = Rec {
            cid: 0,
            start: 10,
            dur: 230,
            flag: 0,
            rec10: [0; 10],
        };
        let release = Rec {
            cid: 1,
            start: 240,
            ..closure
        };
        let other = Rec {
            start: 560,
            ..release
        };
        for phone in *b"tTdD" {
            assert_eq!(split_stop_cost(phone, true, closure, release), 0.0);
            let penalty = split_stop_cost(phone, true, closure, other);
            assert!(penalty > 0.0 && penalty.is_finite());
            assert_eq!(split_stop_cost(phone, false, closure, other), 0.0);
        }
        assert_eq!(split_stop_cost(b's', true, closure, other), 0.0);
    }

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
