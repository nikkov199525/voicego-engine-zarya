use zarya_tts::unitdb::UnitDb;

const PAY: usize = 0x90;
const REC10_OFF: usize = 0x90 + 0x5f4160;
const NREC_OFF: usize = 0x90 + 0x5f415c;

fn empty_db_bytes() -> Vec<u8> {
    vec![0u8; REC10_OFF]
}

#[test]
fn truncated_and_small_inputs_return_errors() {
    assert!(UnitDb::from_bytes(Vec::new()).is_err());
    assert!(UnitDb::from_bytes(vec![0u8; 1000]).is_err());
    let mut data = vec![0u8; REC10_OFF];
    // Huge record count without record payload must fail validation.
    data[NREC_OFF..NREC_OFF + 4].copy_from_slice(&1_000_000u32.to_le_bytes());
    assert!(UnitDb::from_bytes(data).is_err());
    let mut data = empty_db_bytes();
    data[NREC_OFF..NREC_OFF + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(UnitDb::from_bytes(data).is_err());
    assert!(UnitDb::from_bytes(vec![0xffu8; 4096]).is_err());
}

#[test]
fn empty_valid_db_is_safe_for_lookup_and_records() {
    let data = empty_db_bytes();
    let db = UnitDb::from_bytes(data).expect("minimal empty database");
    assert_eq!(db.nrec, 0);
    assert!(db.lookup(b'#', 0, 0, true).is_empty());
    assert!(db.lookup(b'p', b'#', b'a', false).is_empty());
    let mut out = vec![7u32, 8, 9];
    db.lookup_into(b'p', b'#', b'a', true, &mut out);
    assert!(out.is_empty(), "lookup_into must clear caller buffer");
    for cid in [0u32, 1, u32::MAX] {
        let r = db.rec(cid);
        assert_eq!(r.start, 0);
        assert_eq!(r.dur, 0);
        assert_eq!(r.cid, cid);
        assert_eq!(db.rec_dur(cid), 0);
        assert_eq!(db.rec_start(cid), 0);
    }
}

#[test]
fn short_record_block_with_one_record_loads_safely() {
    // nrec = 1: rec10 block + aligned rec20 (20 bytes).
    let mut data = vec![0u8; PAY];
    data.resize(REC10_OFF + 4, 0);
    data[NREC_OFF..NREC_OFF + 4].copy_from_slice(&1u32.to_le_bytes());
    // rec10 is 10 bytes, padded to 12; rec20 starts there and is 20 bytes.
    data.resize(REC10_OFF + 32, 0);
    let db = UnitDb::from_bytes(data).expect("one-record db");
    assert_eq!(db.nrec, 1);
    let r0 = db.rec(0);
    assert_eq!(r0.dur, 0);
    assert_eq!(r0.start, 0);
    let r1 = db.rec(1);
    assert_eq!(r1.dur, 0, "out-of-range id must not panic");
}

#[test]
fn embedded_pcm_with_odd_offset_has_exact_bounds() {
    use std::fs::{self, File};
    use zarya_tts::{SynthEngine, SynthParams};

    let dir = std::env::temp_dir().join(format!("zarya-range-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let mut db = vec![0u8; REC10_OFF + 32];
    let key = 89 * (b'a' as u32 - 0x23) + 0xaa330;
    for (keys, offsets, count) in [
        (PAY, PAY + 0x269ec, 0x9a7b),
        (PAY + 0x2ec9fc, PAY + 0x313410, 0x9a85),
    ] {
        db[keys..keys + 4].copy_from_slice(&key.to_le_bytes());
        for i in 1..count {
            db[keys + i * 4..keys + (i + 1) * 4].copy_from_slice(&u32::MAX.to_le_bytes());
            db[offsets + i * 4..offsets + (i + 1) * 4].copy_from_slice(&1u32.to_le_bytes());
        }
    }
    db[NREC_OFF..NREC_OFF + 4].copy_from_slice(&1u32.to_le_bytes());
    // One 100 ms unit, starting at sample zero.
    db[REC10_OFF + 12 + 4] = (1000 >> 4) as u8;
    db[REC10_OFF + 12 + 5] = ((1000 & 15) << 4) as u8;
    fs::write(dir.join("unitdb.dat"), db).unwrap();
    fs::write(dir.join("meta.tsv"), "name\ttest\nsample_rate\t22050\n").unwrap();
    let mut pcm = Vec::new();
    for i in 0..2205 {
        let value = (6000.0 * (i as f32 * 0.06).sin()) as i16;
        pcm.extend_from_slice(&value.to_le_bytes());
    }
    let mut container = vec![0x7f; 37];
    container.extend_from_slice(&pcm);
    container.extend_from_slice(&[0x55; 17]);
    fs::write(dir.join("samples.pcm"), &pcm).unwrap();
    fs::write(dir.join("container.bin"), container).unwrap();
    let file = || File::open(dir.join("container.bin")).unwrap();
    let len = pcm.len() as u64;
    let normal = SynthEngine::open(&dir).unwrap();
    let embedded = SynthEngine::open_with_sample_range(&dir, file(), 37, len).unwrap();
    let expected = normal.synthesize_vec("а", &SynthParams::default()).unwrap();
    assert!(expected.iter().any(|&v| v != 0));
    assert_eq!(
        embedded
            .synthesize_vec("а", &SynthParams::default())
            .unwrap(),
        expected
    );
    assert!(SynthEngine::open_with_sample_range(&dir, file(), 37, len - 2).is_err());
    assert!(SynthEngine::open_with_sample_range(&dir, file(), 37, len + 1).is_err());
    assert!(SynthEngine::open_with_sample_range(&dir, file(), u64::MAX, len).is_err());
    fs::write(
        dir.join("meta.tsv"),
        "name\ttest\nsample_rate\t22050\ncharacter_gain\tNaN\n",
    )
    .unwrap();
    assert!(SynthEngine::open(&dir).is_err());
    drop((normal, embedded));
    fs::remove_dir_all(dir).unwrap();
}
