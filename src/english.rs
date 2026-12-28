//! English pronunciation approximated with the Russian voice's phone inventory.
//! Dictionary entries take priority over these productive spelling rules.

pub fn letter_name(c: char) -> &'static str {
    match c.to_ascii_lowercase() {
        'a' => "Ej",
        'b' => "Bi",
        'c' => "Ci",
        'd' => "Di",
        'e' => "i",
        'f' => "Ef",
        'g' => "dZy",
        'h' => "EjQ",
        'i' => "aj",
        'j' => "dZEj",
        'k' => "kEj",
        'l' => "El",
        'm' => "Em",
        'n' => "En",
        'o' => "ou",
        'p' => "Pi",
        'q' => "Kju",
        'r' => "ar",
        's' => "Es",
        't' => "Ti",
        'u' => "ju",
        'v' => "Vi",
        'w' => "dab@lju",
        'x' => "Eks",
        'y' => "vaj",
        'z' => "zEd",
        _ => "",
    }
}

fn is_vowel(c: u8) -> bool {
    matches!(c, b'a' | b'e' | b'i' | b'o' | b'u' | b'y')
}

pub fn number_words(n: u64) -> Vec<String> {
    const UNITS: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const TENS: [&str; 10] = [
        "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    fn triplet(n: u64, out: &mut Vec<String>) {
        if n >= 100 {
            out.push(UNITS[(n / 100) as usize].into());
            out.push("hundred".into());
        }
        let rest = n % 100;
        if rest >= 20 {
            out.push(TENS[(rest / 10) as usize].into());
            if rest % 10 != 0 {
                out.push(UNITS[(rest % 10) as usize].into());
            }
        } else if rest != 0 {
            out.push(UNITS[rest as usize].into());
        }
    }
    if n == 0 {
        return vec!["zero".into()];
    }
    let mut out = Vec::new();
    for (scale, word) in [
        (1_000_000_000_000_000_000, "quintillion"),
        (1_000_000_000_000_000, "quadrillion"),
        (1_000_000_000_000, "trillion"),
        (1_000_000_000, "billion"),
        (1_000_000, "million"),
        (1_000, "thousand"),
    ] {
        let group = (n / scale) % 1000;
        if group != 0 {
            triplet(group, &mut out);
            out.push(word.into());
        }
    }
    triplet(n % 1000, &mut out);
    out
}

/// Use the pronunciation of a known stem before trying spelling rules.
/// The suffix is selected from the last sound, not the last written letter.
pub(crate) fn inflected<F>(word: &str, mut lookup: F) -> Option<Vec<(String, bool)>>
where
    F: FnMut(&str) -> Option<Vec<(String, bool)>>,
{
    if word.len() < 4 || !word.bytes().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    let (base, suffix) = ["ing", "ed", "s"]
        .into_iter()
        .find_map(|s| word.strip_suffix(s).map(|w| (w, s)))?;
    let mut stem = if suffix == "s" {
        lookup(base)
            .or_else(|| {
                base.strip_suffix("ie")
                    .and_then(|b| lookup(&format!("{b}y")))
            })
            .or_else(|| base.strip_suffix('e').and_then(&mut lookup))
    } else {
        lookup(base)
            .or_else(|| lookup(&format!("{base}e")))
            .or_else(|| {
                let bytes = base.as_bytes();
                let n = bytes.len();
                if n >= 3 && bytes[n - 1] == bytes[n - 2] && !is_vowel(bytes[n - 1]) {
                    lookup(&base[..n - 1])
                } else {
                    None
                }
            })
            .or_else(|| {
                (suffix == "ed")
                    .then(|| base.strip_suffix('i'))
                    .flatten()
                    .and_then(|b| lookup(&format!("{b}y")))
            })
    }?;
    let last = stem.last()?.0.chars().next()?;
    let voiced = crate::selector::is_voiced_raw(last);
    let ending = match suffix {
        "ing" if matches!(last, 'Z' | 'S') => "Ing",
        "ing" => "$ng",
        "ed" if matches!(last, 't' | 'T' | 'd' | 'D') => "$d",
        "ed" if voiced => "d",
        "ed" => "t",
        _ if matches!(last, 'S' | 'Z') => "Iz",
        _ if matches!(last, 's' | 'z' | 'w' | 'C' | 'Q' | 'W') => "$z",
        _ if voiced => "z",
        _ => "s",
    };
    // The front vowel of a syllabic ending changes the preceding consonant
    // in the voice's Russian inventory. Keep the accent on the stem.
    if ending.starts_with('$') {
        let soft = match last {
            'b' => 'B',
            'd' => 'D',
            'f' => 'F',
            'g' => 'G',
            'k' => 'K',
            'l' => 'L',
            'm' => 'M',
            'n' => 'N',
            'p' => 'P',
            'r' => 'R',
            's' => 'C',
            't' => 'T',
            'v' => 'V',
            'z' => 'w',
            other => other,
        };
        if soft != last {
            stem.last_mut()?.0 = soft.to_string();
        }
    }
    stem.extend(ending.chars().map(|c| (c.to_string(), false)));
    Some(stem)
}

pub fn fallback(word: &str) -> String {
    if word.len() == 1
        || word.bytes().all(|c| c.is_ascii_uppercase())
        || !word.bytes().any(|c| is_vowel(c.to_ascii_lowercase()))
    {
        return word.chars().map(letter_name).collect();
    }
    let word = word.to_ascii_lowercase();
    let bytes = word.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &word[i..];
        let next = bytes.get(i + 1).copied();
        let long =
            i + 3 == bytes.len() && bytes[i + 2] == b'e' && next.is_some_and(|c| !is_vowel(c));
        let rule = [
            ("tion", "SIn"),
            ("sion", "ZIn"),
            ("tch", "Q"),
            ("igh", "aj"),
            ("dge", "dZ"),
            ("eigh", "ej"),
            ("sh", "S"),
            ("ch", "Q"),
            ("th", "s"),
            ("ph", "f"),
            ("wh", "v"),
            ("ck", "k"),
            ("ng", "ng"),
            ("qu", "kv"),
            ("ee", "i"),
            ("ea", "i"),
            ("oo", "u"),
            ("ai", "ej"),
            ("ay", "ej"),
            ("oi", "oj"),
            ("oy", "oj"),
            ("ou", "aJ"),
            ("ow", if rest == "ow" && i > 1 { "oJ" } else { "aJ" }),
            ("oa", "oJ"),
            ("er", "Er"),
            ("ir", "Er"),
            ("ur", "Er"),
            ("ar", "ar"),
            ("or", "or"),
        ]
        .into_iter()
        .find(|(spelling, _)| rest.starts_with(spelling));
        if let Some((spelling, phones)) = rule {
            out.push_str(phones);
            i += spelling.len();
            continue;
        }
        let phones = match bytes[i] {
            b'a' if long => "ej",
            b'i' | b'y' if long => "aj",
            b'o' if long => "oJ",
            b'u' if long => "jU",
            b'e' if i + 1 == bytes.len() && i > 1 => "",
            b'a' => "E",
            b'e' => "E",
            b'i' => "i",
            b'o' => "o",
            b'u' => "a",
            b'y' if i == 0 => "j",
            b'y' => "i",
            b'c' if matches!(next, Some(b'e' | b'i' | b'y')) => "s",
            b'g' if matches!(next, Some(b'e' | b'i' | b'y')) => "dZ",
            b'c' | b'k' => "k",
            b'h' => "x",
            b'w' => "v",
            b'x' => "ks",
            b'b' => "b",
            b'd' => "d",
            b'f' => "f",
            b'g' => "g",
            b'j' => "dZ",
            b'l' => "l",
            b'm' => "m",
            b'n' => "n",
            b'p' => "p",
            b'q' => "k",
            b'r' => "r",
            b's' => "s",
            b't' => "t",
            b'v' => "v",
            b'z' => "z",
            _ => "",
        };
        out.push_str(phones);
        if next == Some(bytes[i]) && !is_vowel(bytes[i]) {
            i += 1;
        }
        i += 1;
    }
    out
}
