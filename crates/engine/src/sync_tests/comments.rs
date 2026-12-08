//! Comments and notes edited at once: nothing anyone wrote is lost.

use super::*;

/// The comment at `cell` on client `i`: (author, text, replies, resolved).
fn comment_at(room: &mut Room, i: usize, cell: &str) -> Option<(String, Vec<String>, bool)> {
    let d = room.clients[i].doc();
    let c = d.wb.active()?.comments.get(&CellRef::parse(cell)?)?.clone();
    Some((c.text, c.replies.into_iter().map(|(_, t)| t).collect(), c.resolved))
}

fn run(room: &mut Room, i: usize, cmd: &str, p: serde_json::Value) {
    room.clients[i].s.execute(cmd, p).expect(cmd);
}

#[test]
fn two_new_comments_on_one_cell_at_once_both_stay() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        run(&mut room, 0, "review.newComment", json!({"cell": "F8", "text": "from0"}));
        run(&mut room, 1, "review.newComment", json!({"cell": "F8", "text": "from1"}));
        room.flush(first);
        room.flush(1 - first);
        assert_converged(&mut room, 0);
        let (text, replies, _) = comment_at(&mut room, 0, "F8").expect("comment");
        let all: Vec<String> = std::iter::once(text).chain(replies).collect();
        assert!(all.contains(&"from0".to_string()) && all.contains(&"from1".to_string()), "first {first}: {all:?}");
        assert_eq!(comment_at(&mut room, 0, "F8"), comment_at(&mut room, 1, "F8"));
    }
}

#[test]
fn two_replies_to_one_thread_at_once_both_stay() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        run(&mut room, 0, "review.newComment", json!({"cell": "F8", "text": "t"}));
        room.settle();
        run(&mut room, 0, "review.replyComment", json!({"cell": "F8", "text": "r0"}));
        run(&mut room, 1, "review.replyComment", json!({"cell": "F8", "text": "r1"}));
        room.flush(first);
        room.flush(1 - first);
        assert_converged(&mut room, 0);
        let (_, replies, _) = comment_at(&mut room, 0, "F8").expect("comment");
        assert!(replies.contains(&"r0".to_string()) && replies.contains(&"r1".to_string()), "first {first}: {replies:?}");
        assert_eq!(comment_at(&mut room, 0, "F8"), comment_at(&mut room, 1, "F8"));
    }
}

#[test]
fn a_reply_and_a_resolve_at_once_both_stay() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        run(&mut room, 0, "review.newComment", json!({"cell": "F8", "text": "t"}));
        room.settle();
        run(&mut room, 0, "review.replyComment", json!({"cell": "F8", "text": "r0"}));
        run(&mut room, 1, "review.resolveComment", json!({"cell": "F8", "resolved": true}));
        room.flush(first);
        room.flush(1 - first);
        assert_converged(&mut room, 0);
        let got = comment_at(&mut room, 0, "F8").expect("comment");
        assert_eq!(got, ("t".to_string(), vec!["r0".to_string()], true), "first {first}");
    }
}

#[test]
fn a_reply_while_the_thread_is_written_again_stays() {
    // The thread's first comment written again (New Comment on its cell) while another replies.
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        run(&mut room, 0, "review.newComment", json!({"cell": "F8", "text": "t"}));
        room.settle();
        run(&mut room, 0, "review.replyComment", json!({"cell": "F8", "text": "r0"}));
        run(&mut room, 1, "review.newComment", json!({"cell": "F8", "text": "t2"}));
        room.flush(first);
        room.flush(1 - first);
        assert_converged(&mut room, 0);
        let got = comment_at(&mut room, 0, "F8");
        // The new first comment stands and the reply written meanwhile stays under it.
        assert_eq!(got, Some(("t2".to_string(), vec!["r0".to_string()], false)), "first {first}");
        assert_eq!(got, comment_at(&mut room, 1, "F8"));
    }
}

#[test]
fn a_note_written_at_once_by_two_ends_the_same_for_both() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        run(&mut room, 0, "review.newNote", json!({"cell": "C5", "text": "n0"}));
        run(&mut room, 1, "review.newNote", json!({"cell": "C5", "text": "n1"}));
        room.flush(first);
        room.flush(1 - first);
        assert_converged(&mut room, 0);
        let got = comment_at(&mut room, 0, "C5").expect("note");
        // The later ordered one stands.
        assert_eq!(got.0, if first == 0 { "n1" } else { "n0" }, "first {first}");
    }
}

/// A note and a thread put on one cell at once: as two threads do, the later steps down under the
/// earlier as its first reply; neither one's text is lost (decided 2026-12-08).
#[test]
fn a_note_and_a_thread_on_one_cell_at_once_both_stay() {
    for (note_by, first) in [(0usize, 0usize), (0, 1), (1, 0), (1, 1)] {
        let mut room = Room::new(2);
        run(&mut room, note_by, "review.newNote", json!({"cell": "G9", "text": "n0"}));
        run(&mut room, 1 - note_by, "review.newComment", json!({"cell": "G9", "text": "t"}));
        room.flush(first);
        room.flush(1 - first);
        assert_converged(&mut room, 0);
        let (text, replies, _) = comment_at(&mut room, 0, "G9").expect("comment");
        // The one ordered first stands; the other is its reply.
        let (head, reply) = if first == note_by { ("n0", "t") } else { ("t", "n0") };
        assert_eq!((text.as_str(), replies), (head, vec![reply.to_string()]), "note by {note_by}, first {first}");
        assert_eq!(comment_at(&mut room, 0, "G9"), comment_at(&mut room, 1, "G9"));
    }
}

#[test]
fn a_note_written_while_it_is_shown_keeps_both() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        run(&mut room, 0, "review.newNote", json!({"cell": "C5", "text": "n0"}));
        run(&mut room, 1, "review.showNote", json!({"cell": "C5"}));
        room.flush(first);
        room.flush(1 - first);
        assert_converged(&mut room, 0);
        let c = room.clients[0].doc().wb.active().expect("sheet").comments.get(&CellRef::parse("C5").expect("ref")).cloned().expect("note");
        assert_eq!((c.text.as_str(), c.visible), ("n0", true), "first {first}");
    }
}

#[test]
fn a_reply_to_a_thread_deleted_at_once_goes_with_it() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        run(&mut room, 0, "review.newComment", json!({"cell": "F8", "text": "t"}));
        room.settle();
        run(&mut room, 0, "review.replyComment", json!({"cell": "F8", "text": "r0"}));
        run(&mut room, 1, "review.deleteComment", json!({"cell": "F8"}));
        room.flush(first);
        room.flush(1 - first);
        assert_converged(&mut room, 0);
        assert_eq!(comment_at(&mut room, 0, "F8"), None, "first {first}");
        assert_eq!(comment_at(&mut room, 1, "F8"), None, "first {first}");
    }
}

#[test]
fn replies_move_with_rows_put_in_while_they_travel() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        run(&mut room, 0, "review.newComment", json!({"cell": "F8", "text": "t"}));
        room.settle();
        run(&mut room, 0, "review.replyComment", json!({"cell": "F8", "text": "r0"}));
        run(&mut room, 1, "home.insertRows", json!({"rows": "2:3"}));
        run(&mut room, 1, "review.replyComment", json!({"cell": "F10", "text": "r1"}));
        room.flush(first);
        room.flush(1 - first);
        assert_converged(&mut room, 0);
        let (text, mut replies, _) = comment_at(&mut room, 0, "F10").expect("moved");
        replies.sort();
        assert_eq!((text.as_str(), replies), ("t", vec!["r0".to_string(), "r1".to_string()]), "first {first}");
    }
}

#[test]
fn undo_takes_back_only_my_reply() {
    let mut room = Room::new(2);
    run(&mut room, 0, "review.newComment", json!({"cell": "F8", "text": "t"}));
    room.settle();
    run(&mut room, 0, "review.replyComment", json!({"cell": "F8", "text": "r0"}));
    run(&mut room, 1, "review.replyComment", json!({"cell": "F8", "text": "r1"}));
    room.settle();
    run(&mut room, 0, "edit.undo", json!({}));
    assert_converged(&mut room, 0);
    for i in 0..2 {
        assert_eq!(comment_at(&mut room, i, "F8"), Some(("t".to_string(), vec!["r1".to_string()], false)), "c{i}");
    }
    run(&mut room, 0, "edit.redo", json!({}));
    assert_converged(&mut room, 0);
    let (_, mut replies, _) = comment_at(&mut room, 1, "F8").expect("comment");
    replies.sort();
    assert_eq!(replies, vec!["r0".to_string(), "r1".to_string()]);
}

#[test]
fn someone_who_joins_late_gets_the_replies_and_can_reply() {
    let mut room = Room::new(2);
    run(&mut room, 0, "review.newComment", json!({"cell": "F8", "text": "t"}));
    run(&mut room, 0, "review.replyComment", json!({"cell": "F8", "text": "r0"}));
    run(&mut room, 1, "review.newComment", json!({"cell": "G9", "text": "u"}));
    room.settle();
    run(&mut room, 1, "review.replyComment", json!({"cell": "G9", "text": "r1"}));
    room.settle();
    join_from_saved_copy(&mut room, 0);
    run(&mut room, 2, "review.replyComment", json!({"cell": "F8", "text": "r2"}));
    run(&mut room, 0, "review.replyComment", json!({"cell": "F8", "text": "r3"}));
    assert_converged(&mut room, 0);
    let (_, mut replies, _) = comment_at(&mut room, 2, "F8").expect("comment");
    replies.sort();
    assert_eq!(replies, vec!["r0".to_string(), "r2".to_string(), "r3".to_string()]);
    assert_eq!(comment_at(&mut room, 2, "G9"), Some(("u".to_string(), vec!["r1".to_string()], false)));
}

/// A thread started on a note's cell by one who had not seen the note, while the note's writer
/// replies to it and (with `delete`) a third, who saw only the note, deletes it. The thread joins
/// the note as a reply (decided 2026-12-08: a note's text is not lost to a thread made at once), so
/// the note stands with both replies; deleted, it goes with them, the joined thread too (the
/// delete wins, also decided then). The same on every client, in every order.
#[test]
fn a_thread_started_on_a_note_not_seen_yet_joins_it() {
    for delete in [false, true] {
        for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let mut room = Room::new(3);
            run(&mut room, 2, "review.newNote", json!({"cell": "C2", "text": "n"}));
            room.flush(2);
            for i in [1, 2] {
                room.deliver(i, usize::MAX);
            }
            run(&mut room, 0, "review.newComment", json!({"cell": "C2", "text": "t"}));
            run(&mut room, 2, "review.replyComment", json!({"cell": "C2", "text": "r"}));
            if delete {
                run(&mut room, 1, "review.deleteComment", json!({"range": "C2"}));
            }
            for i in order {
                room.flush(i);
            }
            assert_converged(&mut room, 0);
            for i in 0..3 {
                let got = comment_at(&mut room, i, "C2").map(|(text, mut replies, resolved)| {
                    replies.sort();
                    (text, replies, resolved)
                });
                let want = (!delete).then(|| ("n".to_string(), vec!["r".to_string(), "t".to_string()], false));
                assert_eq!(got, want, "delete {delete} order {order:?} c{i}");
            }
        }
    }
}

/// One random step of the comment fuzz: comments and notes made, replied to, resolved, shown and
/// deleted, among rows and columns put in and taken out, on a few cells.
fn random_comment_edit(rng: &mut Rng, c: &mut Client) {
    let cell = |rng: &mut Rng| format!("{}{}", (b'B' + rng.below(3) as u8) as char, 2 + rng.below(4));
    let text = |rng: &mut Rng, p: &str| format!("{p}{}", rng.below(100));
    let (cmd, p) = match rng.below(12) {
        0 | 1 => ("review.newComment", json!({"cell": cell(rng), "text": text(rng, "t")})),
        2..=4 => ("review.replyComment", json!({"cell": cell(rng), "text": text(rng, "r")})),
        5 => ("review.newNote", json!({"cell": cell(rng), "text": text(rng, "n")})),
        6 => ("review.resolveComment", json!({"cell": cell(rng), "resolved": rng.below(2) == 0})),
        7 => ("review.showNote", json!({"cell": cell(rng)})),
        8 => ("review.deleteComment", json!({"range": cell(rng)})),
        9 => ("home.insertRows", json!({"rows": format!("{0}:{0}", 1 + rng.below(5))})),
        10 => ("home.deleteRows", json!({"rows": format!("{0}:{0}", 1 + rng.below(5))})),
        _ => {
            let col = (b'A' + rng.below(4) as u8) as char;
            (if rng.below(2) == 0 { "home.insertColumns" } else { "home.deleteColumns" }, json!({"cols": format!("{col}:{col}")}))
        }
    };
    drop(c.s.execute(cmd, p));
}

/// Several people working on a few comments at once, with undo and redo among the edits: all end
/// the same, no key given out afresh, and no reply written is lost unless its thread was deleted.
#[test]
fn random_comment_edits_converge() {
    let seeds: u64 = std::env::var("SYNC_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(200);
    for seed in 1..=seeds {
        if std::env::var("SYNC_SEED").is_ok_and(|x| x != seed.to_string()) {
            continue;
        }
        let mut rng = Rng(seed.wrapping_mul(0xA24B_AED4_963E_E407) | 1);
        let n = 2 + (seed % 2) as usize;
        let mut room = Room::new(n);
        for _ in 0..100 {
            let i = rng.below(n as u64) as usize;
            match rng.below(6) {
                0 if rng.below(5) == 0 => {
                    let cmd = if rng.below(3) == 0 { "edit.redo" } else { "edit.undo" };
                    drop(room.clients[i].s.execute(cmd, json!({})));
                }
                0..=2 => random_comment_edit(&mut rng, &mut room.clients[i]),
                3 => room.flush(i),
                _ => {
                    let max = 1 + rng.below(3) as usize;
                    room.deliver(i, max)
                }
            }
        }
        assert_converged(&mut room, seed);
        let redone = crate::sync_obj::KEYS_REDONE.with(|c| c.replace(0));
        assert_eq!(redone, 0, "seed {seed}: object keys were given out afresh");
    }
}

/// Comments and replies that come in are put on the model one by one: none turns the sheet's
/// comments into JSON (a paste of many comments made that cost grow with their square).
#[test]
fn comments_that_come_in_turn_no_list_into_json() {
    let mut room = Room::new(2);
    for r in 0..20 {
        run(&mut room, 0, "review.newComment", json!({"cell": format!("H{}", r + 2), "text": format!("t{r}")}));
        run(&mut room, 0, "review.replyComment", json!({"cell": format!("H{}", r + 2), "text": format!("r{r}")}));
    }
    room.flush(0);
    let made = || crate::sync_obj::ITEMS_MADE.with(|c| c.get());
    let before = made();
    room.deliver(1, usize::MAX);
    assert_eq!(made() - before, 0, "the comments came in");
    assert_converged(&mut room, 0);
    assert_eq!(comment_at(&mut room, 1, "H21"), Some(("t19".to_string(), vec!["r19".to_string()], false)));
}

/// Someone who opens the copy saved midway (the xlsx written, read back, and the meta) has the
/// same ids as the others for what was made before: sheets, notes and threads, their replies
/// (a note's too), merges and names. Its snapshot meta is the others', and the edits each makes to
/// those objects afterwards land on the same ones everywhere.
#[test]
fn a_late_joiner_from_the_saved_copy_has_the_same_ids() {
    let mut room = Room::new(2);
    run(&mut room, 1, "home.insertSheet", json!({"before": 1}));
    room.settle();
    Arc::make_mut(&mut room.clients[1].doc().wb).active_sheet = 0;
    run(&mut room, 0, "review.newComment", json!({"cell": "F8", "text": "t"}));
    run(&mut room, 0, "review.replyComment", json!({"cell": "F8", "text": "r0"}));
    run(&mut room, 1, "review.newNote", json!({"cell": "C2", "text": "n"}));
    // A thread put on the note at once: it joins the note as a reply.
    run(&mut room, 0, "review.newComment", json!({"cell": "C2", "text": "t2"}));
    run(&mut room, 0, "home.mergeCells", json!({"range": "H2:I3"}));
    run(&mut room, 1, "home.mergeCells", json!({"range": "A20:B21"}));
    run(&mut room, 0, "formulas.defineName", json!({"name": "Zed", "refersTo": "=1"}));
    run(&mut room, 1, "formulas.defineName", json!({"name": "Alpha", "refersTo": "=2"}));
    room.settle();
    run(&mut room, 1, "review.replyComment", json!({"cell": "F8", "text": "r1"}));
    run(&mut room, 1, "review.replyComment", json!({"cell": "C2", "text": "nr"}));
    room.settle();
    assert_eq!(comment_at(&mut room, 0, "C2").map(|c| c.1.len()), Some(2), "a note with replies");
    join_from_saved_copy(&mut room, 0);
    let meta = |room: &mut Room, i: usize| room.clients[i].doc().sync_snapshot().expect("snapshot").1;
    let (late, first) = (meta(&mut room, 2), meta(&mut room, 0));
    assert_eq!(late, first, "the same ids for everything");
    let shape = |room: &mut Room, i: usize| normalized(&room.clients[i].doc().sync_confirmed().expect("confirmed"));
    let (late, first) = (shape(&mut room, 2), shape(&mut room, 0));
    assert_eq!(late, first, "the saved copy is the confirmed workbook, the note's replies too");
    assert_eq!(comment_at(&mut room, 2, "C2").map(|c| c.1.len()), Some(2));
    // Each edits what was there before the third came.
    run(&mut room, 2, "review.replyComment", json!({"cell": "F8", "text": "r2"}));
    run(&mut room, 2, "home.unmergeCells", json!({"range": "H2:I3"}));
    run(&mut room, 2, "formulas.defineName", json!({"name": "Alpha", "refersTo": "=3"}));
    run(&mut room, 0, "review.deleteComment", json!({"range": "C2"}));
    run(&mut room, 1, "review.resolveComment", json!({"cell": "F8", "resolved": true}));
    run(&mut room, 1, "formulas.deleteName", json!({"name": "Zed"}));
    run(&mut room, 0, "home.insertRows", json!({"rows": "1:1"}));
    assert_converged(&mut room, 0);
    for i in 0..3 {
        assert_eq!(comment_at(&mut room, i, "F9"), Some(("t".into(), vec!["r0".into(), "r1".into(), "r2".into()], true)), "c{i}");
        assert_eq!(comment_at(&mut room, i, "C3"), None);
        let wb = &room.clients[i].doc().wb;
        assert!(!wb.sheets[0].merges.iter().any(|m| m.a1() == "H3:I4") && wb.sheets[0].merges.iter().any(|m| m.a1() == "A21:B22"));
        let names: Vec<_> = wb.names.iter().map(|n| (n.name.as_str(), n.formula.as_str())).collect();
        assert_eq!(names, [("Alpha", "3")], "c{i}");
    }
}

/// Comment ops in 0.15's shape (`{"at", "v": {author, text, replies, ...}}`: a new comment, a
/// change of its whole `v`, one of a comment the document started with) ordered among 0.16 edits:
/// every 0.16 editor takes them the same way, so the room stays in step (what they become is
/// pinned below; 0.15 and 0.16 editors in one room are kept apart by the server).
#[test]
fn comment_ops_in_0_15_shape_are_taken_alike_everywhere() {
    use crate::sync_obj::{ObjEdit, ObjKind, initial_key};
    let mut room = Room::new(3);
    run(&mut room, 0, "review.newComment", json!({"cell": "F8", "text": "t"}));
    room.settle();
    let s = room.clients[0].doc().wb.sheets[0].sync_id;
    let v = |text: &str, replies: serde_json::Value| json!({"author": "old", "text": text, "replies": replies, "threaded": true, "resolved": false, "visible": false});
    let put = |key: u64, at: (u32, u32), v: serde_json::Value, props: Option<Vec<String>>| Op::Obj {
        s,
        kind: ObjKind::Comment,
        key,
        edit: ObjEdit::Put { item: json!({"at": {"row": at.0, "col": at.1}, "v": v}), props, ends: Vec::new(), sizes: Vec::new() },
    };
    let note = initial_key(s, ObjKind::Comment, 0);
    let ops = vec![
        put(9_000_001, (1, 6), v("x", json!([["a", "r"]])), None),
        put(9_000_001, (1, 6), v("y", json!([["a", "r"], ["b", "s"]])), Some(vec!["v".into()])),
        put(note, (4, 2), v("n2", json!([])), Some(vec!["v".into()])),
    ];
    let base = room.server.log.len() as u64;
    room.server.log.push((usize::MAX, 0, base, ops));
    // Edits of the 0.16 editors at the same time.
    run(&mut room, 1, "review.replyComment", json!({"cell": "F8", "text": "r1"}));
    run(&mut room, 2, "review.replyComment", json!({"cell": "C5", "text": "r2"}));
    run(&mut room, 0, "home.insertRows", json!({"rows": "1:1"}));
    assert_converged(&mut room, 0);
    // Read as 0.16 items they carry no text or replies: the new one is an empty comment and the
    // changes of `v` change nothing a 0.16 comment has. The others' edits stay.
    for i in 0..3 {
        let got: Vec<_> = ["G3", "C6", "F9"].iter().map(|c| comment_at(&mut room, i, c)).collect();
        let want = [Some((String::new(), vec![], false)), Some(("n".into(), vec!["r2".into()], false)), Some(("t".into(), vec!["r1".into()], false))];
        assert_eq!(got, want, "c{i}");
    }
}

/// A copy saved while 0.15 was in use: its meta (the same version, 2) has no reply lists, 0.15
/// having none. Everyone who opens it works the replies' keys out alike, edits along and ends
/// alike; someone who comes later from their saved copy too.
#[test]
fn a_copy_saved_by_0_15_without_reply_keys_opens_and_edits_along() {
    let mut room = Room::new(2);
    run(&mut room, 0, "review.newComment", json!({"cell": "F8", "text": "t"}));
    run(&mut room, 0, "review.replyComment", json!({"cell": "F8", "text": "r0"}));
    run(&mut room, 1, "review.newComment", json!({"cell": "B9", "text": "u"}));
    room.settle();
    run(&mut room, 1, "review.replyComment", json!({"cell": "F8", "text": "r1"}));
    run(&mut room, 0, "review.replyComment", json!({"cell": "B9", "text": "v0"}));
    room.settle();
    let (wb, meta, _) = room.clients[0].doc().sync_snapshot().expect("snapshot");
    let mut m: serde_json::Value = serde_json::from_str(&meta).expect("meta");
    for list in ["keys", "ids", "recs", "order", "zs"] {
        if let Some(l) = m[list].as_array_mut() {
            l.retain(|e| e[1] != "Reply");
        }
    }
    let old = m.to_string();
    assert_ne!(old, meta, "the 0.16 meta had reply lists");
    assert_eq!(m["v"], 2);
    let bytes = gridcraft_xlsx::write_xlsx(&wb).expect("write");
    let mut room = Room { server: Server::default(), clients: Vec::new() };
    for k in 0..3u64 {
        let (back, _) = gridcraft_xlsx::read_xlsx(&bytes).expect("read");
        let mut s = Session::new();
        s.add_document(DocState::new(back, None, "t".into()));
        s.active_mut().expect("doc").sync_join(&old, (1000 * (k + 1), 1000), 0, 0).expect("join");
        room.clients.push(Client { s, seen: 0 });
    }
    run(&mut room, 0, "review.replyComment", json!({"cell": "F8", "text": "a"}));
    run(&mut room, 1, "review.deleteComment", json!({"range": "B9"}));
    run(&mut room, 2, "home.insertRows", json!({"rows": "1:1"}));
    run(&mut room, 2, "review.replyComment", json!({"cell": "F9", "text": "b"}));
    run(&mut room, 1, "review.resolveComment", json!({"cell": "F8", "resolved": true}));
    assert_converged(&mut room, 0);
    for i in 0..3 {
        let mut f = comment_at(&mut room, i, "F9").expect("thread");
        f.1.sort();
        assert_eq!(f, ("t".into(), vec!["a".into(), "b".into(), "r0".into(), "r1".into()], true), "c{i}");
        assert_eq!(comment_at(&mut room, i, "B10"), None, "c{i}");
    }
    join_from_saved_copy(&mut room, 1);
    // The reply keys worked out from the 0.15 copy went into the meta saved since: a later joiner
    // has everyone's.
    let meta = |room: &mut Room, i: usize| room.clients[i].doc().sync_snapshot().expect("snapshot").1;
    let first = meta(&mut room, 0);
    assert!(first.contains("\"Reply\""), "{first}");
    for i in 1..4 {
        assert_eq!(meta(&mut room, i), first, "c{i}");
    }
    run(&mut room, 3, "review.replyComment", json!({"cell": "F9", "text": "late"}));
    run(&mut room, 0, "home.deleteRows", json!({"rows": "1:1"}));
    assert_converged(&mut room, 0);
    assert_eq!(comment_at(&mut room, 3, "F8").map(|c| c.1.len()), Some(5));
}
