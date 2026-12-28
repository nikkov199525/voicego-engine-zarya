use std::fs;
use std::path::PathBuf;
use zarya_tts::g2p::{self, TargetItem};

fn raw_text(text: &str, dict: &g2p::Dictionary) -> String {
    let segs = g2p::text_to_segments(text, dict);
    let mut out = String::new();
    for seg in segs {
        let mut cur: Vec<char> = Vec::new();
        for item in &seg.items {
            match item {
                TargetItem::Phone(tp) => {
                    if tp.sym != "#" && !tp.sym.is_empty() {
                        if let Some(c) = tp.sym.chars().next() {
                            cur.push(c);
                        }
                    }
                }
                TargetItem::PauseMs(_) => {
                    if !cur.is_empty() {
                        g2p::apply_voicing_chars(&mut cur);
                        out.push('#');
                        out.extend(cur.iter());
                        out.push('#');
                        cur.clear();
                    }
                }
            }
        }
        if !cur.is_empty() {
            g2p::apply_voicing_chars(&mut cur);
            out.push('#');
            out.extend(cur.iter());
            out.push('#');
        }
    }
    out
}

fn temp_dir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("zarya-test-{}-{tag}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn stress_override_changes_raw_phone() {
    let mut dict = g2p::builtin_dictionary();
    assert_eq!(raw_text("мама", &dict), "#mam@#");
    dict.load_str("мама\t2").unwrap();
    assert_eq!(raw_text("мама", &dict), "#m^ma#");
}

#[test]
fn pronunciation_override_and_validation() {
    let mut dict = g2p::builtin_dictionary();
    dict.load_str("мама\tm a m a").unwrap();
    assert_eq!(raw_text("мама", &dict), "#mama#");
    assert!(dict
        .load_str("[pronunciation]\nмама\tQ X badsym\n")
        .is_err());
}

#[test]
fn invalid_overlay_does_not_apply_partial_changes() {
    let mut dict = g2p::builtin_dictionary();
    let before = raw_text("мама", &dict);
    assert!(dict
        .load_str("[stress]\nмама\t2\n[pronunciation]\nслово\tinvalid\n")
        .is_err());
    assert_eq!(raw_text("мама", &dict), before);
    let missing = std::env::temp_dir().join(format!("zarya-missing-{}.tsv", std::process::id()));
    assert!(dict.load_file(&missing).is_err());
}

#[test]
fn overlay_directory_loading() {
    let dir = temp_dir("overlay");
    fs::write(dir.join("ru_stress.tsv"), "мама\t2\n").unwrap();
    fs::write(dir.join("ru_abbreviations.tsv"), "т.к.\tтак как\n").unwrap();
    let mut dict = g2p::builtin_dictionary();
    let n = dict.load_dir(&dir).unwrap();
    assert_eq!(n, 2);
    assert_eq!(raw_text("мама", &dict), "#m^ma#");
    let abbr = raw_text("т.к.", &dict);
    assert!(abbr.starts_with("#tak"), "abbr {abbr}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn homograph_context_rules() {
    let dir = temp_dir("homograph");
    fs::write(
        dir.join("ru_homographs.tsv"),
        "тест\tprev=в\t2\nтест\t-\t1\n",
    )
    .unwrap();
    let mut dict = g2p::builtin_dictionary();
    dict.load_file(&dir).unwrap();
    let a = raw_text("в тест", &dict);
    let b = raw_text("тест", &dict);
    assert_ne!(a, b);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn builtin_dictionary_is_populated() {
    let d = g2p::builtin_dictionary();
    let st = d.stats();
    assert!(st.stress >= 4000, "stats {st:?}");
    assert!(st.homographs > 0);
    assert!(st.abbreviations > 0);
    assert!(st.numbers > 0);
}
