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
fn pack_hints_fill_gaps_without_replacing_dictionary_or_context() {
    let dir = temp_dir("pack_hints");
    let path = dir.join("extra_stress.tsv");
    let mut d = g2p::builtin_dictionary();
    let old = d.stats();
    let lock = raw_text("дверной замок", &d);
    assert_eq!(d.merge_pack_stress(&dir).unwrap(), 0);
    fs::write(&path, "мама\t2\nзамок\t1\nпёстрый\t2\nКалунари\t1\n").unwrap();
    assert_eq!(d.merge_pack_stress(&dir).unwrap(), 1);
    assert_eq!(d.merge_pack_stress(&dir).unwrap(), 0);
    assert_eq!(d.stats().stress, old.stress + 1);
    assert_eq!(raw_text("мама", &d), "#mam@#");
    assert_eq!(raw_text("дверной замок", &d), lock);
    assert_eq!(raw_text("калунари", &d), raw_text("ка́лунари", &d));
    assert_ne!(raw_text("калунари", &d), raw_text("калунари́", &d));
    d.load_str("калунари\t4").unwrap();
    assert_eq!(raw_text("калунари", &d), raw_text("калунари́", &d));
    assert_eq!(d.stats().stress, old.stress + 1);
    for data in [
        "куламор\t2\nмама\t0",
        "куламор\t4",
        "куламор\t2\nкуламор\t1",
    ] {
        fs::write(&path, data).unwrap();
        assert!(d.merge_pack_stress(&dir).is_err());
        assert_eq!(d.stats().stress, old.stress + 1);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn indexed_forms_are_exact_and_respect_overrides() {
    let dir = temp_dir("bulk_forms");
    let file = dir.join("stress.zlex");
    let text = dir.join("extra_stress.tsv");
    let forms = "замок\t1\nкалунари\t1\nмама\t2\nмуланари\t2\n";
    fs::write(
        &file,
        zarya_tts::stress_index::compile(forms.as_bytes()).unwrap(),
    )
    .unwrap();
    let mut d = g2p::builtin_dictionary();
    let old = d.stats();
    let lock = raw_text("дверной замок", &d);
    let unlisted = raw_text("калунария", &d);
    fs::write(&text, "муланари\t0").unwrap();
    assert!(d.merge_pack_stress(&dir).is_err());
    assert_eq!(d.stats().stress, old.stress);
    fs::write(&text, "муланари\t4").unwrap();
    assert_eq!(d.merge_pack_stress(&dir).unwrap(), 2);
    assert_eq!(d.merge_pack_stress(&dir).unwrap(), 0);
    assert_eq!(d.stats().stress, old.stress + 2);
    assert_eq!(raw_text("дверной замок", &d), lock);
    assert_eq!(raw_text("мама", &d), "#mam@#");
    assert_eq!(raw_text("калунари", &d), raw_text("ка́лунари", &d));
    assert_ne!(raw_text("калунари", &d), raw_text("калунари́", &d));
    assert_eq!(raw_text("калунария", &d), unlisted);
    assert_eq!(raw_text("муланари", &d), raw_text("муланари́", &d));
    let mut other = d.clone();
    other.load_str("калунари\t3").unwrap();
    assert_eq!(raw_text("калунари", &other), raw_text("калуна́ри", &d));
    assert_ne!(raw_text("калунари", &other), raw_text("калунари", &d));
    assert_eq!(other.stats().stress, old.stress + 2);
    fs::write(file, "bad").unwrap();
    let mut clean = g2p::builtin_dictionary();
    assert!(clean.merge_pack_stress(&dir).is_err());
    assert_eq!(clean.stats().stress, old.stress);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restored_yo_respects_spelling_context_and_user_entries() {
    let dir = temp_dir("yo_index");
    let mut d = g2p::builtin_dictionary();
    for (plain, full) in [
        ("учетная запись", "учётная запись"),
        ("отчет сохранен", "отчёт сохранён"),
        ("счетчик", "счётчик"),
        ("приемник", "приёмник"),
        ("еще", "ещё"),
        ("идет загрузка", "идёт загрузка"),
        ("отключен", "отключён"),
    ] {
        assert_eq!(raw_text(plain, &d), raw_text(full, &d), "{plain}");
    }
    assert_ne!(raw_text("все", &d), raw_text("всё", &d));
    assert_ne!(raw_text("отче́т", &d), raw_text("отчёт", &d));
    let old = raw_text("дверной замок", &d);
    let path = dir.join("yo.zlex");
    let index = g2p::builtin_dictionary().stats();
    fs::write(&path, "broken").unwrap();
    fs::write(dir.join("extra_stress.tsv"), "калунари\t3\n").unwrap();
    assert!(d.merge_pack_stress(&dir).is_err());
    assert_eq!(d.stats().stress, index.stress);
    let rows = "все\t1\nелочка\t1\nзамок\t2\nмама\t1\n";
    fs::write(
        &path,
        zarya_tts::stress_index::compile(rows.as_bytes()).unwrap(),
    )
    .unwrap();
    d.merge_pack_stress(&dir).unwrap();
    assert_eq!(raw_text("елочка", &d), raw_text("ёлочка", &d));
    assert_eq!(raw_text("мама", &d), "#mam@#");
    assert_eq!(raw_text("дверной замок", &d), old);
    assert_ne!(raw_text("все", &d), raw_text("всё", &d));
    d.load_str("отчет\t2\nелочка\t1").unwrap();
    assert_eq!(raw_text("отчет", &d), raw_text("отче́т", &d));
    assert_eq!(raw_text("елочка", &d), raw_text("е́лочка", &d));
    fs::remove_dir_all(dir).unwrap();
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
