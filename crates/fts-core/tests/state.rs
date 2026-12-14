use fts_core::state::{Ensure, State, DB_VERSION};
use tempfile::tempdir;

fn open() -> (tempfile::TempDir, State) {
    let dir = tempdir().unwrap();
    let st = State::open(&dir.path().join("state.db")).unwrap();
    (dir, st)
}

#[test]
fn watermark_advances_to_highest_covered_uid() {
    let (_d, mut st) = open();
    let g = "0123456789abcdef0123456789abcdef";
    assert_eq!(st.mark_committed(g, &[1, 2, 3], &[]).unwrap(), 3);
    assert_eq!(st.mark_committed(g, &[5, 6], &[]).unwrap(), 6);
    assert_eq!(st.mark_committed(g, &[4], &[]).unwrap(), 6);
}

#[test]
fn mailbox_starting_above_one_and_with_expunge_gaps_gets_watermark() {
    let (_d, mut st) = open();
    let g = "0123456789abcdef0123456789abcdef";
    // A migrated/recreated mailbox can start at a high UID and have gaps from
    // messages expunged before indexing; the watermark must still advance.
    assert_eq!(st.mark_committed(g, &[1942910, 1942913, 1942920], &[]).unwrap(), 1942920);
    assert_eq!(st.mark_committed(g, &[1942925], &[]).unwrap(), 1942925);
}

#[test]
fn open_repairs_legacy_zero_watermark_from_covered_ranges() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("state.db");
    let g = "0123456789abcdef0123456789abcdef";
    {
        let st = State::open(&path).unwrap();
        drop(st);
    }
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO mailbox(guid, uidvalidity, last_indexed_uid, db_version, updated_at) VALUES (?1, 7, 0, ?2, 0)",
            rusqlite::params![g, DB_VERSION],
        ).unwrap();
        conn.execute("INSERT INTO covered(guid, lo, hi) VALUES (?1, 1942910, 1942915)", rusqlite::params![g]).unwrap();
    }
    let st = State::open(&path).unwrap();
    assert_eq!(st.last_indexed_uid(g).unwrap(), 1942915);
}

#[test]
fn expunged_uids_count_as_covered() {
    let (_d, mut st) = open();
    let g = "0123456789abcdef0123456789abcdef";
    assert_eq!(st.mark_committed(g, &[1, 2, 3, 4, 5, 6], &[]).unwrap(), 6);
    assert_eq!(st.mark_committed(g, &[], &[7]).unwrap(), 7);
    assert_eq!(st.mark_committed(g, &[9], &[]).unwrap(), 9);
}

#[test]
fn last_indexed_uid_reads_watermark() {
    let (_d, mut st) = open();
    let g = "0123456789abcdef0123456789abcdef";
    assert_eq!(st.last_indexed_uid(g).unwrap(), 0);
    st.mark_committed(g, &[1, 2], &[]).unwrap();
    assert_eq!(st.last_indexed_uid(g).unwrap(), 2);
}

#[test]
fn uidvalidity_mismatch_resets_mailbox() {
    let (_d, mut st) = open();
    let g = "0123456789abcdef0123456789abcdef";
    assert!(matches!(st.ensure_mailbox(g, 100, DB_VERSION).unwrap(), Ensure::Ok(_)));
    st.mark_committed(g, &[1, 2, 3], &[]).unwrap();
    st.enqueue_expunges(g, &[9]).unwrap();
    assert!(matches!(st.ensure_mailbox(g, 101, DB_VERSION).unwrap(), Ensure::Reset));
    assert_eq!(st.last_indexed_uid(g).unwrap(), 0);
    assert_eq!(st.mark_committed(g, &[1], &[]).unwrap(), 1);
    assert!(st.take_expunges(g, 10).unwrap().is_empty());
    assert!(matches!(st.ensure_mailbox(g, 101, DB_VERSION).unwrap(), Ensure::Ok(r) if r.uidvalidity == 101));
}

#[test]
fn db_version_mismatch_resets_mailbox() {
    let (_d, mut st) = open();
    let g = "0123456789abcdef0123456789abcdef";
    st.ensure_mailbox(g, 100, DB_VERSION).unwrap();
    st.mark_committed(g, &[1, 2], &[]).unwrap();
    assert!(matches!(st.ensure_mailbox(g, 100, DB_VERSION + 1).unwrap(), Ensure::Reset));
    assert_eq!(st.last_indexed_uid(g).unwrap(), 0);
}

#[test]
fn expunge_queue_dedupes_and_limits() {
    let (_d, mut st) = open();
    let g = "0123456789abcdef0123456789abcdef";
    st.enqueue_expunges(g, &[5, 3, 3, 1]).unwrap();
    assert_eq!(st.take_expunges(g, 2).unwrap(), vec![1, 3]);
    assert_eq!(st.take_expunges(g, 10).unwrap(), vec![5]);
    assert!(st.take_expunges(g, 10).unwrap().is_empty());
}

#[test]
fn clear_expunges_removes_only_given() {
    let (_d, mut st) = open();
    let g = "0123456789abcdef0123456789abcdef";
    st.enqueue_expunges(g, &[1, 2, 3]).unwrap();
    st.clear_expunges(g, &[2]).unwrap();
    assert_eq!(st.take_expunges(g, 10).unwrap(), vec![1, 3]);
}

#[test]
fn state_survives_reopen_and_lists_mailboxes() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("state.db");
    let g = "0123456789abcdef0123456789abcdef";
    {
        let mut st = State::open(&path).unwrap();
        st.ensure_mailbox(g, 5, DB_VERSION).unwrap();
        st.mark_committed(g, &[1, 2], &[]).unwrap();
        st.enqueue_expunges(g, &[8]).unwrap();
    }
    let mut st = State::open(&path).unwrap();
    assert_eq!(st.last_indexed_uid(g).unwrap(), 2);
    assert_eq!(st.known_mailboxes().unwrap(), vec![g.to_string()]);
    assert_eq!(st.take_expunges(g, 10).unwrap(), vec![8]);
    st.forget_mailbox(g).unwrap();
    assert!(st.known_mailboxes().unwrap().is_empty());
    assert_eq!(st.last_indexed_uid(g).unwrap(), 0);
}

#[test]
fn mailbox_row_is_readable() {
    let (_d, mut st) = open();
    let g = "0123456789abcdef0123456789abcdef";
    assert!(st.mailbox(g).unwrap().is_none());
    st.ensure_mailbox(g, 77, DB_VERSION).unwrap();
    st.mark_committed(g, &[1, 2], &[]).unwrap();
    let row = st.mailbox(g).unwrap().unwrap();
    assert_eq!(row.uidvalidity, 77);
    assert_eq!(row.last_indexed_uid, 2);
    assert_eq!(row.db_version, DB_VERSION);
}

#[test]
fn peek_expunges_does_not_remove_rows() {
    let (_d, mut st) = open();
    let g = "0123456789abcdef0123456789abcdef";
    st.enqueue_expunges(g, &[5, 3, 1]).unwrap();
    assert_eq!(st.peek_expunges(g, 2).unwrap(), vec![1, 3]);
    assert_eq!(st.peek_expunges(g, 10).unwrap(), vec![1, 3, 5]);
    st.clear_expunges(g, &[1, 3, 5]).unwrap();
    assert!(st.peek_expunges(g, 10).unwrap().is_empty());
}

#[test]
fn out_of_order_updates_still_track_max_uid() {
    let (_d, mut st) = open();
    let g = "0123456789abcdef0123456789abcdef";
    assert_eq!(st.mark_committed(g, &[4, 5], &[]).unwrap(), 5);
    assert_eq!(st.mark_committed(g, &[1, 2], &[]).unwrap(), 5);
    assert_eq!(st.mark_committed(g, &[], &[3]).unwrap(), 5);
}
