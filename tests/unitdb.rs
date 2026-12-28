use zarya_tts::unitdb::UnitDb;

fn compact_db(keys: &[u32], records: u32) -> Vec<u8> {
    let mut data = b"ZARYAUB1".to_vec();
    let count = keys.len() as u32;
    for value in [count, count, count, count, records] {
        data.extend(value.to_le_bytes());
    }
    for _ in 0..2 {
        for &key in keys {
            data.extend(key.to_le_bytes());
        }
        for offset in 0..count {
            data.extend(offset.to_le_bytes());
        }
        data.extend(vec![0; keys.len() * 4]);
    }
    data.extend(vec![0; (records as usize * 10 + 3) & !3]);
    data.extend(vec![0; records as usize * 20]);
    data
}

fn empty_db_bytes() -> Vec<u8> {
    compact_db(&[], 0)
}

#[test]
fn truncated_and_small_inputs_return_errors() {
    assert!(UnitDb::from_bytes(Vec::new()).is_err());
    assert!(UnitDb::from_bytes(vec![0u8; 1000]).is_err());
    let mut data = empty_db_bytes();
    // Huge record count without record payload must fail validation.
    data[24..28].copy_from_slice(&1_000_000u32.to_le_bytes());
    assert!(UnitDb::from_bytes(data).is_err());
    let mut data = empty_db_bytes();
    data[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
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
    let data = compact_db(&[], 1);
    let db = UnitDb::from_bytes(data).expect("one-record db");
    assert_eq!(db.nrec, 1);
    let r0 = db.rec(0);
    assert_eq!(r0.dur, 0);
    assert_eq!(r0.start, 0);
    let r1 = db.rec(1);
    assert_eq!(r1.dur, 0, "out-of-range id must not panic");
}

#[test]
fn legacy_indices_are_parsed_from_their_contents() {
    let base = 89u32;
    let wildcard = |phone: u8| base * (base * (base - 1) + u32::from(phone - b'#')) + base - 1;
    for header_len in [28usize, 144, 200] {
        let mut data = vec![0; header_len];
        data[..4].copy_from_slice(&[255, 254, 0, 0]);
        data[20..24].copy_from_slice(&(header_len as u32).to_le_bytes());
        // Two different-sized key groups and contiguous terminal id lists.
        for value in [
            0,
            wildcard(b'a'),
            0,
            1,
            0,
            0,
            1,
            0,
            wildcard(b'a'),
            wildcard(b'b'),
            0,
            1,
            2,
            0,
            1,
            2,
            3,
            4,
        ] {
            data.extend(u32::to_le_bytes(value));
        }
        // Four records; first feature byte terminates the numbered ids.
        data.extend([0; 40]);
        let rec20 = data.len();
        data.extend([0; 80]);
        for i in 0..4 {
            data[rec20 + i * 20 + 4] = 4;
        }
        let db = UnitDb::from_bytes(data.clone()).unwrap();
        assert_eq!(db.nrec, 4);
        assert_eq!(db.lookup(b'a', 0, 0, true), vec![0, 1]);
        assert_eq!(db.lookup(b'b', 0, 0, false), vec![2, 3]);
        assert!(UnitDb::from_bytes(data[..rec20].to_vec()).is_err());
    }
}

#[test]
fn older_padded_synthetic_index_remains_readable() {
    let key = 89u32 * (89 * 88 + u32::from(b'a' - b'#')) + 88;
    let mut data = vec![0; 144];
    for (keys, candidates) in [(7, 11), (8, 13)] {
        data.extend(key.to_le_bytes());
        for _ in 1..keys {
            data.extend(u32::MAX.to_le_bytes());
        }
        data.extend(0u32.to_le_bytes());
        for _ in 1..keys {
            data.extend(1u32.to_le_bytes());
        }
        data.extend(vec![0; 4 * candidates]);
    }
    data.extend(1u32.to_le_bytes());
    data.extend([0; 12]);
    let mut record = [0; 20];
    record[4] = 4;
    data.extend(record);
    let db = UnitDb::from_bytes(data).unwrap();
    assert_eq!(db.nrec, 1);
    assert_eq!(db.lookup(b'a', 0, 0, true), vec![0]);
    assert_eq!(db.lookup(b'a', 0, 0, false), vec![0]);
}

#[test]
fn embedded_pcm_with_odd_offset_has_exact_bounds() {
    use std::fs::{self, File};
    use zarya_tts::{SynthEngine, SynthParams};

    let dir = std::env::temp_dir().join(format!("zarya-range-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let key = 89 * (89 * 88 + (b'a' as u32 - u32::from(b'#'))) + 88;
    let mut db = compact_db(&[key], 1);
    let rec20 = db.len() - 20;
    // One 100 ms unit, starting at sample zero.
    db[rec20 + 4] = (1000 >> 4) as u8;
    db[rec20 + 5] = ((1000 & 15) << 4) as u8;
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
