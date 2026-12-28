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
            ("tion", "S@n"),
            ("sion", "Z@n"),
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
            ("ou", "au"),
            ("ow", "au"),
            ("oa", "ou"),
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
            b'o' if long => "ou",
            b'u' if long => "ju",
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
