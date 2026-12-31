//! Unit-selection scoring over candidate halves.
//!
//! The selector picks a left half and a right half for each target phone,
//! minimizing predicted-duration error plus candidate-rank and splice
//! penalties while preferring paired halves of the same recorded unit.

use crate::unitdb::{Rec, UnitDb};
use std::collections::HashMap;

pub fn is_vowel_raw(c: char) -> bool {
    matches!(
        c,
        'a' | 'A'
            | 'e'
            | 'E'
            | 'i'
            | 'I'
            | 'o'
            | 'O'
            | 'u'
            | 'U'
            | 'y'
            | '@'
            | '^'
            | '$'
            | 'J'
            | 'Y'
            | 'H'
    )
}

pub fn is_stressed_vowel_raw(c: char) -> bool {
    matches!(c, 'a' | 'A' | 'e' | 'E' | 'i' | 'o' | 'O' | 'u' | 'U' | 'y')
}

pub(crate) fn is_voiced_raw(c: char) -> bool {
    is_vowel_raw(c)
        || matches!(
            c,
            'b' | 'B'
                | 'd'
                | 'D'
                | 'g'
                | 'G'
                | 'v'
                | 'V'
                | 'z'
                | 'w'
                | 'Z'
                | 'q'
                | 'h'
                | 'm'
                | 'M'
                | 'n'
                | 'N'
                | 'l'
                | 'L'
                | 'r'
                | 'R'
                | 'j'
        )
}
/// Base phone duration in 0.1 ms ticks for voice sonya, calibrated from
/// reference utterance measurements with per-symbol ridge regression plus context terms.
fn dur_base(ch: char) -> f64 {
    match ch {
        'p' => 475.0,
        'R' => 363.9,
        '$' => 574.0,
        'V' => 410.0,
        'e' => 890.6,
        't' => 700.0,
        'm' => 606.0,
        'a' => 878.0,
        '@' => 605.0,
        'T' => 979.5,
        'k' => 616.0,
        'g' => 822.8,
        'D' => 795.0,
        'l' => 485.0,
        'y' => 640.0,
        'C' => 1025.0,
        'v' => 458.3,
        'o' => 797.9,
        'd' => 704.4,
        'N' => 586.3,
        'O' => 795.0,
        'Z' => 542.3,
        '^' => 790.0,
        'j' => 411.0,
        'n' => 573.7,
        'c' => 1255.0,
        'M' => 685.7,
        'r' => 427.1,
        'S' => 1165.0,
        'I' => 608.3,
        'J' => 632.9,
        'H' => 600.0,
        'L' => 510.5,
        'A' => 1021.1,
        'b' => 657.0,
        's' => 832.0,
        'i' => 691.1,
        'W' => 1443.6,
        'Q' => 1150.0,
        // Rare / boundary / unprompted symbols keep the earlier voice table.
        'u' => 621.0,
        'U' => 622.0,
        'E' => 898.0,
        'K' => 549.0,
        'P' => 220.0,
        'x' => 900.0,
        'f' => 720.0,
        'z' => 824.0,
        'G' => 998.0,
        'F' => 1244.0,
        'X' => 1147.0,
        'w' => 798.0,
        'B' => 650.0,
        '?' => 180.0,
        'h' => 800.0,
        _ => 700.0,
    }
}

fn is_stressed_vowel(ch: char) -> bool {
    matches!(
        ch,
        'a' | 'A' | 'e' | 'E' | 'i' | 'o' | 'O' | 'u' | 'U' | 'y'
    )
}

/// Predicted duration target in 0.1 ms ticks using the fitted context model.
pub fn target_ticks_ctx(ch: char, prev: char, next: char, word_start: bool, word_end: bool) -> f64 {
    let v = is_vowel_raw(ch);
    let mut log_d = dur_base(ch).max(1.0).ln();
    let before_b = next == '#';
    if before_b {
        log_d += if v { 0.680 } else { 0.706 };
    }
    if word_end && !before_b {
        log_d += if v { 0.042 } else { -0.003 };
    }
    if word_start {
        log_d += if v { 0.014 } else { -0.067 };
    }
    if !v {
        if is_stressed_vowel(next) {
            log_d += 0.112;
        } else if is_vowel_raw(next) {
            log_d += -0.026;
        }
        if is_vowel_raw(prev) {
            log_d += 0.054;
        }
        if is_vowel_raw(prev) && is_vowel_raw(next) {
            log_d += 0.010;
        }
    } else if is_vowel_raw(next) {
        log_d += -0.027;
    }
    log_d.exp()
}

/// In connected speech, stops have a short closure at the onset and a much
/// longer one between vowels. Spell-out uses its own articulation model.
pub(crate) fn speech_ticks(target: f64, prev: char, ch: char, next: char, stressed: bool) -> f64 {
    match (prev, ch, next) {
        ('#', 'o', 'J') => 1460.0,
        ('o', 'J', 'p') => 1100.0,
        ('H', 'J', 's') => 1030.0,
        ('n', '^', 'o') => 1030.0,
        ('#', 'z', 'd') => 1100.0,
        ('z', 'd', 'r') => 880.0,
        ('d', 'r', 'a') => 640.0,
        ('v', 'J', 'j') => 880.0,
        ('J', 'j', 'T') => 310.0,
        ('j', 'T', '$') => 1170.0,
        ('o', 'W', 'Y') => 1150.0,
        ('W', 'Y', 'P') => 330.0,
        ('#', 'o', 'W') => 1170.0,
        ('^', 'o', 'W') => 1050.0,
        ('#', 'g', 'r') => 1120.0,
        ('#', 'p' | 'P' | 't', _) => 320.0,
        ('#', 'k' | 'K', _) => 420.0,
        ('#', 'v', 'I') => 920.0,
        ('#', 'v', 'y') => 680.0,
        ('#', 'v' | 'V', _) => 760.0,
        ('#', 'd', _) => 870.0,
        ('#', 'j', _) => target.max(580.0),
        ('#', 's' | 'S', _) => target.max(1000.0),
        (_, 'p' | 't' | 'k', '#') => 1800.0,
        ('N' | 'W', '$', '#') => 1800.0,
        (_, 'i', '#') if stressed => 1700.0,
        (_, 'p' | 'P' | 'k', _) => target.max(810.0),
        (_, 'K', _) => target.max(850.0),
        (_, 'D', _) => target.max(940.0),
        (_, 'f' | 'Z', _) => target.max(830.0),
        (_, 'V', _) => target.max(500.0),
        (_, 'y' | 'u' | 'U', _) if stressed => target.max(730.0),
        (_, 't', _) => target.max(780.0),
        (_, 'a', _) if stressed => target.max(960.0),
        _ => target,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct HalfChoice {
    pub cid_l: u32,
    pub cid_r: u32,
    pub paired: bool,
    pub dur_l: u32,
    pub dur_r: u32,
}

#[derive(Clone, Copy)]
pub(crate) struct ScoredChoice {
    pub choice: HalfChoice,
    pub cost: f64,
}

#[derive(Default)]
pub struct SelectScratch {
    rec_l: Vec<Rec>,
    rec_r: Vec<Rec>,
    order: Vec<usize>,
    sdurs: Vec<u32>,
    pair_map: HashMap<([u8; 10], u32), Vec<usize>>,
    pub(crate) preferred_start: Option<u32>,
}

/// Select one left-half and one right-half candidate for an interior phone.
pub fn select_half_pair(
    u: &UnitDb,
    l_ids: &[u32],
    r_ids: &[u32],
    target: f64,
    rank_w: f64,
    paired_bonus: f64,
    splice_pen: f64,
    sc: &mut SelectScratch,
) -> Option<HalfChoice> {
    half_candidates(
        u,
        l_ids,
        r_ids,
        target,
        rank_w,
        paired_bonus,
        splice_pen,
        1,
        sc,
    )
    .first()
    .map(|c| c.choice)
}

/// Keep several competitive alternatives so adjacent phones can be selected
/// together. The original duration/rank score supplies the acoustic prior.
pub(crate) fn half_candidates(
    u: &UnitDb,
    l_ids: &[u32],
    r_ids: &[u32],
    target: f64,
    rank_w: f64,
    paired_bonus: f64,
    splice_pen: f64,
    count: usize,
    sc: &mut SelectScratch,
) -> Vec<ScoredChoice> {
    if l_ids.is_empty() || r_ids.is_empty() {
        return Vec::new();
    }
    sc.rec_l.clear();
    sc.rec_l.reserve(l_ids.len());
    for &c in l_ids {
        sc.rec_l.push(u.rec(c));
    }
    sc.rec_r.clear();
    sc.rec_r.reserve(r_ids.len());
    for &c in r_ids {
        sc.rec_r.push(u.rec(c));
    }
    sc.pair_map.clear();
    for (j, r) in sc.rec_r.iter().enumerate() {
        sc.pair_map.entry((r.rec10, r.start)).or_default().push(j);
    }
    sc.order.clear();
    sc.order.extend(0..r_ids.len());
    let rec_r = &sc.rec_r;
    sc.order.sort_by_key(|&j| rec_r[j].dur);
    sc.sdurs.clear();
    sc.sdurs.extend(sc.order.iter().map(|&j| sc.rec_r[j].dur));
    let nl = l_ids.len() as f64;
    let nr = r_ids.len() as f64;
    let denom = |n: f64| if n > 1.0 { n - 1.0 } else { 1.0 };
    let mut best: Vec<(f64, usize, usize, bool)> = Vec::with_capacity(count);
    let mut consider = |cost: f64, i: usize, j: usize, paired: bool| {
        if best.len() == count && best.last().is_some_and(|b| cost >= b.0) {
            return;
        }
        if let Some(position) = best.iter().position(|b| b.1 == i && b.2 == j) {
            if best[position].0 <= cost {
                return;
            }
            best.remove(position);
        }
        let position = best.partition_point(|b| b.0 <= cost);
        best.insert(position, (cost, i, j, paired));
        if best.len() > count {
            best.pop();
        }
    };
    let max_target = target.max(150.0);
    for (i, r_l) in sc.rec_l.iter().enumerate() {
        let dl = r_l.dur as f64;
        // Prefer continuing a contiguous recorded span when its duration
        // and context are competitive with the other candidates.
        let continuity = if r_l.follows(sc.preferred_start) {
            -0.12
        } else {
            0.0
        };
        if let Some(js) = r_l
            .next_starts()
            .find_map(|start| sc.pair_map.get(&(r_l.rec10, start)))
        {
            for &j in js {
                if !sc.rec_r[j].follows(r_l.unbroken_end()) {
                    continue;
                }
                let sum = dl + sc.rec_r[j].dur as f64;
                let dur_cost = (sum - target).abs() / max_target;
                let rk = rank_w * (i as f64 / denom(nl) + j as f64 / denom(nr));
                let cost = dur_cost + rk - paired_bonus + continuity;
                consider(cost, i, j, true);
            }
        }
        let want = target - dl;
        let k = if want <= 0.0 {
            0
        } else {
            sc.sdurs.partition_point(|&d| (d as f64) < want)
        };
        let lo = k.saturating_sub(8);
        let hi = (k + 8).min(sc.order.len());
        for kk in lo..hi {
            let j = sc.order[kk];
            let sum = dl + sc.rec_r[j].dur as f64;
            let dur_cost = (sum - target).abs() / max_target;
            let rk = rank_w * (i as f64 / denom(nl) + j as f64 / denom(nr));
            let cost = dur_cost + rk + splice_pen + continuity;
            consider(cost, i, j, false);
        }
        for j in 0..r_ids.len().min(4) {
            let sum = dl + sc.rec_r[j].dur as f64;
            let dur_cost = (sum - target).abs() / max_target;
            let rk = rank_w * (i as f64 / denom(nl) + j as f64 / denom(nr));
            let cost = dur_cost + rk + splice_pen + continuity;
            consider(cost, i, j, false);
        }
    }
    best.into_iter()
        .map(|(cost, i, j, paired)| ScoredChoice {
            choice: HalfChoice {
                cid_l: l_ids[i],
                cid_r: r_ids[j],
                paired,
                dur_l: sc.rec_l[i].dur,
                dur_r: sc.rec_r[j].dur,
            },
            cost,
        })
        .collect()
}
