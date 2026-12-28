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
