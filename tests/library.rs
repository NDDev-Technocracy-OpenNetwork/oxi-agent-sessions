use oxi_agent_sessions::{
    Actor, Anchor, AnchorKind, Delivery, Error, Event, Kind, Mode, QueryGap, QueryTelemetry,
    Record, Request, Response, SelectionOutcome, Snapshot, Status,
};

const DAWN: &str = include_str!("../fixtures/dawn.jsonl");
const WATER: &str = include_str!("../fixtures/water.jsonl");
const SALT: &str = include_str!("../fixtures/salt.jsonl");
const TIDE: &str = include_str!("../fixtures/tide.jsonl");

fn records(input: &str) -> Vec<Record> {
    input
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}

fn event<'a>(batch: &'a mut [Record], id: &str) -> &'a mut Event {
    batch
        .iter_mut()
        .find_map(|r| match r {
            Record::Event { event } if event.id == id => Some(event.as_mut()),
            _ => None,
        })
        .unwrap()
}

fn replay(batch: &[Record]) -> Snapshot {
    let mut snapshot = Snapshot::default();
    snapshot.apply(batch).unwrap();
    snapshot
}

fn trace(id: &str) -> Request {
    Request {
        mode: Mode::Trace,
        anchor: Anchor::Id(id.into()),
        project: "glaze".into(),
        scope: "kiln".into(),
        valid_at: u64::MAX,
        known_at: u64::MAX,
        max_reads: 6,
        max_bytes: 8192,
        expected_generation: None,
    }
}

fn withdraw(id: &str) -> Record {
    Record::Withdraw { id: id.into() }
}

fn assert_gap(response: &Response) {
    assert_eq!(response.status, Status::Unknown);
    assert_eq!(response.current, None);
    assert!(response.gap.is_some());
}

#[test]
fn replay_order_partition_and_duplicates_preserve_generation_and_citations() {
    let mut batch = records(TIDE);
    let expected = replay(&batch).query(&trace("m")).unwrap();
    assert_eq!(expected.current.as_deref(), Some("a"));
    assert_eq!(expected.evidence.len(), 2);
    let mut snapshot = Snapshot::default();
    batch.reverse();
    for part in batch.chunks(2) {
        snapshot.apply(part).unwrap();
    }
    snapshot.apply(&batch).unwrap();
    assert_eq!(snapshot.generation(), expected.generation);
    assert_eq!(snapshot.query(&trace("m")).unwrap(), expected);
}

#[test]
fn late_collisions_do_not_commit_a_partial_withdrawal() {
    let mut batch = records(DAWN);
    let mut snapshot = replay(&batch);
    let before = snapshot.query(&trace("a")).unwrap();
    let mut changed = event(&mut batch, "a").clone();
    let mut same_triple = changed.clone();
    changed.text.push('!');
    same_triple.id = "other".into();
    for conflict in [
        Record::Event {
            event: Box::new(changed),
        },
        Record::Event {
            event: Box::new(same_triple),
        },
        Record::Witness {
            id: "a".into(),
            actor: Actor::Agent,
            delivery: Delivery::Direct,
            seen: 2,
        },
    ] {
        assert_eq!(
            snapshot.apply(&[withdraw("a"), conflict]),
            Err(Error::Collision)
        );
        assert_eq!(snapshot.query(&trace("a")).unwrap(), before);
    }
    snapshot.apply(&[withdraw("a")]).unwrap();
    let mut pinned = trace("a");
    pinned.expected_generation = Some(before.generation);
    assert_eq!(snapshot.query(&pinned), Err(Error::StaleGeneration));
}

#[test]
fn invalid_records_and_requests_are_not_evidence_gaps() {
    let mut batch = records(DAWN);
    let reply = event(&mut batch, "a").clone();
    let mut snapshot = Snapshot::default();
    for bad in [
        Event {
            revision: 0,
            ..reply.clone()
        },
        Event {
            id: "a".repeat(97),
            ..reply.clone()
        },
        Event {
            project: "*".into(),
            ..reply.clone()
        },
        Event {
            text: String::new(),
            ..reply.clone()
        },
        Event {
            cites: vec!["q".into(); 17],
            ..reply
        },
    ] {
        assert_eq!(
            snapshot.apply(&[Record::Event {
                event: Box::new(bad)
            }]),
            Err(Error::InvalidRecord)
        );
    }
    snapshot.apply(&batch).unwrap();
    for bad in [
        Request {
            max_reads: 0,
            ..trace("a")
        },
        Request {
            max_bytes: 1,
            ..trace("a")
        },
        Request {
            scope: "*".into(),
            ..trace("a")
        },
        Request {
            anchor: Anchor::Text(" ".into()),
            ..trace("a")
        },
    ] {
        assert_eq!(snapshot.query(&bad), Err(Error::InvalidQuery));
    }
    let missing = snapshot.query(&trace("absent")).unwrap();
    assert_gap(&missing);
    assert!(missing.evidence.is_empty());
    assert_eq!((missing.work.reads, missing.work.evidence_bytes), (1, 2));
}

#[test]
fn observation_and_effective_ticks_independently_gate_replacements() {
    for (input, valid_at, known_at, current) in [
        (WATER, 3, 5, "a"),
        (WATER, 4, 4, "a"),
        (WATER, 4, 5, "b"),
        (SALT, 2, 6, "a"),
        (SALT, 2, 7, "c"),
    ] {
        let request = Request {
            valid_at,
            known_at,
            ..trace("a")
        };
        let result = replay(&records(input)).query(&request).unwrap();
        assert_eq!(result.status, Status::Supported);
        assert_eq!(result.current.as_deref(), Some(current));
    }
}

#[test]
fn only_an_observable_direct_owner_witness_can_support_a_reply() {
    let mut batch = records(DAWN);
    batch.retain(|r| !matches!(r, Record::Witness { .. }));
    let mut snapshot = replay(&batch);
    for extra in [
        vec![],
        vec![Record::Witness {
            id: "a".into(),
            actor: Actor::Owner,
            delivery: Delivery::Direct,
            seen: 8,
        }],
    ] {
        snapshot.apply(&extra).unwrap();
        let result = snapshot
            .query(&Request {
                known_at: 7,
                ..trace("a")
            })
            .unwrap();
        assert_gap(&result);
        assert!(result.complete);
        let a = result.evidence.iter().find(|c| c.event.id == "a").unwrap();
        assert_eq!(
            (a.actor, a.delivery, a.witnessed_at),
            (Actor::Unknown, Delivery::Unknown, None)
        );
    }
    let later = snapshot
        .query(&Request {
            known_at: 8,
            ..trace("a")
        })
        .unwrap();
    assert_eq!(later.current.as_deref(), Some("a"));

    for (actor, delivery) in [
        (Actor::Owner, Delivery::Relay),
        (Actor::Tool, Delivery::Direct),
    ] {
        let mut snapshot = replay(&batch);
        snapshot
            .apply(&[Record::Witness {
                id: "a".into(),
                actor,
                delivery,
                seen: 2,
            }])
            .unwrap();
        assert_gap(&snapshot.query(&trace("a")).unwrap());
    }
}

#[test]
fn a_withdrawal_reaches_revisions_and_mirrors_even_after_replay() {
    let mut batch = records(TIDE);
    batch.extend(records(SALT));
    for withdrawn in ["c", "m"] {
        let mut snapshot = replay(&[withdraw(withdrawn)]);
        snapshot.apply(&batch).unwrap();
        snapshot.apply(&batch).unwrap();
        for id in ["a", "m", "c"] {
            let response = snapshot.query(&trace(id)).unwrap();
            assert_gap(&response);
            assert!(response.evidence.is_empty());
        }
        let historical = snapshot
            .query(&Request {
                known_at: 2,
                ..trace("q")
            })
            .unwrap();
        assert_gap(&historical);
        assert_eq!(historical.evidence.len(), 1);
        assert_eq!(historical.evidence[0].event.id, "q");
    }
}

#[test]
fn hidden_dependencies_are_redacted_and_predecessors_stay_blocked_in_scope() {
    let mut snapshot = replay(&records(WATER));
    snapshot.apply(&[withdraw("b")]).unwrap();
    for tick in [2, 9] {
        let mut request = Request {
            valid_at: tick,
            known_at: tick,
            ..trace("a")
        };
        let blocked = snapshot.query(&request).unwrap();
        assert_gap(&blocked);
        assert!(!blocked.complete);
        let encoded = serde_json::to_string(&blocked).unwrap();
        assert!(!encoded.contains("\"b\"") && !encoded.contains("satin"));
        request.scope = "store".into();
        assert_eq!(
            snapshot.query(&request).unwrap().current.as_deref(),
            Some("a")
        );
    }

    let mut batch = records(DAWN);
    event(&mut batch, "a").cites = vec!["absent-note".into(), "x".into(), "k".into()];
    batch.push(withdraw("q"));
    let blocked = replay(&batch).query(&trace("a")).unwrap();
    assert_gap(&blocked);
    assert!(!blocked.complete);
    assert_eq!(blocked.evidence.len(), 1);
    let reply = &blocked.evidence[0].event;
    assert_eq!(reply.id, "a");
    assert!(reply.cites.is_empty() && reply.reply_to.is_none());
    assert!(
        !serde_json::to_string(&blocked)
            .unwrap()
            .contains("absent-note")
    );
}

#[test]
fn distinct_terms_rank_before_id_and_citations_cover_utf8_bytes() {
    let mut batch = records(DAWN);
    event(&mut batch, "n").text = "Rim rim rim".into();
    event(&mut batch, "u").text = "Indigo rim".into();
    event(&mut batch, "a").text = "Café glaze.".into();
    let snapshot = replay(&batch);
    let mut search = Request {
        mode: Mode::Search,
        anchor: Anchor::Text("RIM  indigo\trim".into()),
        ..trace("q")
    };
    let ranked = snapshot.query(&search).unwrap();
    assert_eq!(ranked.work.scanned, 4);
    let ids: Vec<_> = ranked
        .evidence
        .iter()
        .map(|c| c.event.id.as_str())
        .collect();
    assert_eq!(ids, ["q", "u", "n"]);
    search.anchor = Anchor::Text("CAFÉ".into());
    let result = snapshot.query(&search).unwrap();
    assert_eq!(result.evidence.len(), 1);
    let citation = &result.evidence[0];
    assert_eq!(citation.event.text, "Café glaze.");
    assert_eq!((citation.start, citation.end), (0, "Café glaze.".len()));
    assert_eq!(
        citation.sha256,
        "4f50e7c54f3ada73e8dc3bb4bc76f7b7fbf81a29c169bbd16a1f3b0a464142e1"
    );
}

#[test]
fn a_partial_trace_cannot_support_a_choice_even_if_the_first_reply_fits() {
    let snapshot = replay(&records(WATER));
    let mut request = trace("q");
    let full = snapshot.query(&request).unwrap();
    assert_eq!(full.current.as_deref(), Some("b"));
    request.max_reads = 4;
    request.max_bytes = serde_json::to_vec(&full.evidence).unwrap().len();
    assert_eq!(snapshot.query(&request).unwrap(), full);
    for (reads, bytes, charged) in [(3, request.max_bytes, 3), (4, request.max_bytes - 1, 4)] {
        request.max_reads = reads;
        request.max_bytes = bytes;
        let cut = snapshot.query(&request).unwrap();
        assert_gap(&cut);
        assert!(!cut.complete);
        assert_eq!(cut.evidence.len(), 2);
        assert_eq!(cut.work.reads, charged);
        assert_eq!(
            cut.work.evidence_bytes,
            serde_json::to_vec(&cut.evidence).unwrap().len()
        );
    }
}

fn item(id: &str, kind: Kind, text: &str) -> Event {
    Event {
        id: id.into(),
        source: "loom.console".into(),
        native: id.into(),
        revision: 1,
        project: "glaze".into(),
        scope: "kiln".into(),
        kind,
        role: "user".into(),
        effective: 1,
        seen: 1,
        text: text.into(),
        reply_to: None,
        cites: Vec::new(),
        corrects: None,
        supersedes: None,
        mirror_of: None,
    }
}

fn direct_owner(id: &str, seen: u64) -> Record {
    Record::Witness {
        id: id.into(),
        actor: Actor::Owner,
        delivery: Delivery::Direct,
        seen,
    }
}

fn text_request(mode: Mode, query: &str) -> Request {
    Request {
        mode,
        anchor: Anchor::Text(query.into()),
        ..trace("q")
    }
}

fn evidence_ids(response: &Response) -> Vec<&str> {
    response
        .evidence
        .iter()
        .map(|row| row.event.id.as_str())
        .collect()
}

#[test]
fn text_trace_selects_question_component_over_verbose_note_distractors() {
    let mut reply = item("a", Kind::Reply, "Use a matte finish.");
    reply.reply_to = Some("q".into());
    let mut reply_copy = reply.clone();
    reply_copy.id = "a_copy".into();
    reply_copy.native = "a_copy".into();
    reply_copy.mirror_of = Some("a".into());
    let note = item(
        "n_verbose",
        Kind::Note,
        "indigo rim bowl firing temperature summary",
    );
    let mut note_copy = note.clone();
    note_copy.id = "n_copy".into();
    note_copy.native = "n_copy".into();
    note_copy.mirror_of = Some("n_verbose".into());

    let snapshot = replay(&[
        Record::Event {
            event: Box::new(note),
        },
        Record::Event {
            event: Box::new(note_copy),
        },
        Record::Event {
            event: Box::new(item("q", Kind::Question, "indigo rim selection")),
        },
        Record::Event {
            event: Box::new(reply),
        },
        Record::Event {
            event: Box::new(reply_copy),
        },
        direct_owner("a", 2),
    ]);

    let search = snapshot
        .query(&text_request(Mode::Search, "indigo rim bowl firing"))
        .unwrap();
    assert_eq!(evidence_ids(&search), ["n_verbose", "q"]);

    let traced = snapshot
        .query(&text_request(Mode::Trace, "indigo rim bowl firing"))
        .unwrap();
    assert_eq!(traced.status, Status::Supported);
    assert_eq!(traced.current.as_deref(), Some("a"));
    assert!(traced.complete && traced.gap.is_none());
    assert_eq!(evidence_ids(&traced), ["q", "a"]);
    assert_eq!(traced.work.reads, 3);
}

#[test]
fn text_trace_combines_split_terms_and_refuses_false_promotion() {
    let mut split_reply = item("a_split", Kind::Reply, "Use matte finish");
    split_reply.reply_to = Some("q_split".into());
    let mut other_reply = item("a_other", Kind::Reply, "Keep cobalt clay");
    other_reply.reply_to = Some("q_other".into());
    let split_snapshot = replay(&[
        Record::Event {
            event: Box::new(item("n_all", Kind::Note, "indigo rim matte finish notes")),
        },
        Record::Event {
            event: Box::new(item("q_other", Kind::Question, "indigo rim jar")),
        },
        Record::Event {
            event: Box::new(other_reply),
        },
        direct_owner("a_other", 2),
        Record::Event {
            event: Box::new(item("q_split", Kind::Question, "indigo cup")),
        },
        Record::Event {
            event: Box::new(split_reply),
        },
        direct_owner("a_split", 2),
    ]);
    let split = split_snapshot
        .query(&text_request(Mode::Trace, "indigo rim matte finish"))
        .unwrap();
    assert_eq!(split.status, Status::Supported);
    assert_eq!(split.current.as_deref(), Some("a_split"));
    assert_eq!(evidence_ids(&split), ["a_split", "q_split"]);

    // Adversarial: higher-scoring unanswered/relay/withdrawn question vs lower-scoring answered one.
    let mut low_reply = item("a_low", Kind::Reply, "Use gloss.");
    low_reply.reply_to = Some("q_low".into());
    let common = vec![
        Record::Event {
            event: Box::new(item("q_low", Kind::Question, "indigo lid")),
        },
        Record::Event {
            event: Box::new(low_reply),
        },
        direct_owner("a_low", 2),
        Record::Event {
            event: Box::new(item("q_high", Kind::Question, "indigo rim finish spec")),
        },
    ];

    let unanswered = replay(&common)
        .query(&text_request(Mode::Trace, "indigo rim finish"))
        .unwrap();
    assert_gap(&unanswered);
    assert_eq!(unanswered.gap.as_deref(), Some("no_direct_reply"));
    assert_eq!(evidence_ids(&unanswered), ["q_high"]);

    let mut relay_batch = common.clone();
    let mut relay_reply = item("r_high", Kind::Reply, "Matte");
    relay_reply.reply_to = Some("q_high".into());
    relay_batch.push(Record::Event {
        event: Box::new(relay_reply),
    });
    relay_batch.push(Record::Witness {
        id: "r_high".into(),
        actor: Actor::Owner,
        delivery: Delivery::Relay,
        seen: 2,
    });
    let relay = replay(&relay_batch)
        .query(&text_request(Mode::Trace, "indigo rim finish"))
        .unwrap();
    assert_gap(&relay);
    assert_eq!(relay.gap.as_deref(), Some("no_direct_reply"));
    assert_eq!(evidence_ids(&relay), ["q_high", "r_high"]);

    let mut withdrawn_batch = common;
    let mut first = item("a_high", Kind::Reply, "Matte");
    first.reply_to = Some("q_high".into());
    let mut second = item("b_high", Kind::Reply, "Satin");
    second.reply_to = Some("q_high".into());
    second.supersedes = Some("a_high".into());
    withdrawn_batch.extend([
        Record::Event {
            event: Box::new(first),
        },
        direct_owner("a_high", 2),
        Record::Event {
            event: Box::new(second),
        },
        direct_owner("b_high", 3),
        withdraw("b_high"),
    ]);
    let blocked = replay(&withdrawn_batch)
        .query(&text_request(Mode::Trace, "indigo rim finish"))
        .unwrap();
    assert_gap(&blocked);
    assert!(!blocked.complete);
    assert_eq!(blocked.gap.as_deref(), Some("missing_evidence"));
    assert_eq!(evidence_ids(&blocked), ["q_high", "a_high"]);
}

#[test]
fn text_trace_fails_closed_on_tied_question_components() {
    let mut a1 = item("a1", Kind::Reply, "Matte");
    a1.reply_to = Some("q1".into());
    let snapshot = replay(&[
        Record::Event {
            event: Box::new(item("q1", Kind::Question, "indigo rim bowl")),
        },
        Record::Event {
            event: Box::new(a1),
        },
        direct_owner("a1", 2),
        Record::Event {
            event: Box::new(item("q2", Kind::Question, "indigo rim plate")),
        },
    ]);
    let tied = snapshot
        .query(&text_request(Mode::Trace, "indigo rim"))
        .unwrap();
    assert_eq!(tied.status, Status::Unknown);
    assert_eq!(tied.current, None);
    assert!(!tied.complete);
    assert_eq!(tied.gap.as_deref(), Some("ambiguous_match"));
    assert!(tied.evidence.is_empty());
    assert_eq!((tied.work.reads, tied.work.evidence_bytes), (1, 2));

    let notes = replay(&[
        Record::Event {
            event: Box::new(item("n1", Kind::Note, "indigo rim")),
        },
        Record::Event {
            event: Box::new(item("n2", Kind::Note, "indigo rim")),
        },
    ]);
    let fallback = notes
        .query(&text_request(Mode::Trace, "indigo rim"))
        .unwrap();
    assert_eq!(fallback.status, Status::Unknown);
    assert_eq!(fallback.gap.as_deref(), Some("missing_question"));
    assert_eq!(evidence_ids(&fallback), ["n1"]);
}

#[test]
fn text_trace_scales_across_large_non_isomorphic_snapshot_and_enforces_budgets() {
    let mut batch = Vec::new();
    for i in 0..45usize {
        let root = format!("d{i:02}_root");
        batch.push(Record::Event {
            event: Box::new(item(
                &root,
                Kind::Note,
                &format!("ochre glaze bowl finish log {i}"),
            )),
        });
        for (idx, kind) in [Kind::Quote, Kind::Commit, Kind::Review, Kind::Merge]
            .into_iter()
            .enumerate()
        {
            let mut ev = item(
                &format!("d{i:02}_{idx}"),
                kind,
                &format!("ochre glaze bowl finish entry {i} {idx}"),
            );
            ev.cites = vec![root.clone()];
            batch.push(Record::Event {
                event: Box::new(ev),
            });
        }
    }
    for i in 0..45usize {
        let qid = format!("other_q{i:02}");
        let text = if i.is_multiple_of(2) {
            format!("ochre glaze tray {i}")
        } else {
            format!("ochre vessel {i}")
        };
        batch.push(Record::Event {
            event: Box::new(item(&qid, Kind::Question, &text)),
        });
        let aid = format!("other_a{i:02}");
        let mut reply = item(&aid, Kind::Reply, &format!("keep raw {i}"));
        reply.reply_to = Some(qid);
        batch.push(Record::Event {
            event: Box::new(reply),
        });
        batch.push(direct_owner(&aid, 2));
    }

    let mut r1 = item("win_a1", Kind::Reply, "bowl matte");
    r1.reply_to = Some("win_q".into());
    let mut r2 = item("win_a2", Kind::Reply, "finish satin");
    r2.reply_to = Some("win_q".into());
    r2.supersedes = Some("win_a1".into());
    r2.effective = 2;
    r2.seen = 3;
    batch.extend([
        Record::Event {
            event: Box::new(item("win_q", Kind::Question, "ochre glaze option")),
        },
        Record::Event {
            event: Box::new(r1),
        },
        direct_owner("win_a1", 2),
        Record::Event {
            event: Box::new(r2),
        },
        direct_owner("win_a2", 3),
    ]);

    let snapshot = replay(&batch);
    let mut reversed = batch;
    reversed.reverse();
    let reversed_snapshot = replay(&reversed);
    assert_eq!(snapshot.generation(), reversed_snapshot.generation());

    let mut req = text_request(Mode::Trace, "ochre glaze bowl finish");
    req.max_reads = 10;
    req.max_bytes = 16_384;
    let full = snapshot.query(&req).unwrap();
    assert!(full.work.scanned >= 318);
    assert_eq!(full.status, Status::Supported);
    assert_eq!(full.current.as_deref(), Some("win_a2"));
    assert_eq!(evidence_ids(&full), ["win_q", "win_a1", "win_a2"]);
    assert_eq!(reversed_snapshot.query(&req).unwrap(), full);

    let full_bytes = serde_json::to_vec(&full.evidence).unwrap().len();
    for (max_reads, max_bytes, expected_gap) in [
        (1, full_bytes, "read_limit"),
        (3, full_bytes, "read_limit"),
        (10, 2, "byte_limit"),
        (10, full_bytes - 1, "byte_limit"),
    ] {
        let cut = snapshot
            .query(&Request {
                max_reads,
                max_bytes,
                ..req.clone()
            })
            .unwrap();
        assert_gap(&cut);
        assert!(!cut.complete);
        assert_eq!(cut.gap.as_deref(), Some(expected_gap));
        assert_eq!(
            cut.work.evidence_bytes,
            serde_json::to_vec(&cut.evidence).unwrap().len()
        );
    }
}

fn assert_reconciled(
    response: &Response,
    telemetry: &QueryTelemetry,
    mode: Mode,
    anchor: AnchorKind,
) {
    assert_eq!(telemetry.schema, 1);
    assert_eq!(telemetry.mode, mode);
    assert_eq!(telemetry.anchor_kind, anchor);
    assert_eq!(telemetry.scanned_rows, response.work.scanned);
    assert_eq!(telemetry.reads, response.work.reads);
    assert_eq!(telemetry.evidence_bytes, response.work.evidence_bytes);
    assert_eq!(telemetry.evidence_count, response.evidence.len());
    assert_eq!(telemetry.status, response.status);
    assert_eq!(telemetry.complete, response.complete);
    let expected_gap = telemetry.gap.map(|g| {
        serde_json::to_value(g)
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned()
    });
    assert_eq!(expected_gap, response.gap);

    let encoded = serde_json::to_string(telemetry).unwrap();
    let decoded: QueryTelemetry = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, *telemetry);
    let mut with_extra: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    with_extra["extra_field"] = serde_json::json!(1);
    assert!(serde_json::from_value::<QueryTelemetry>(with_extra).is_err());
}

#[test]
fn query_with_telemetry_reconciles_all_outcomes_and_gaps() {
    // 1. ExactId on Search and Trace (Supported).
    let dawn = replay(&records(DAWN));
    for mode in [Mode::Search, Mode::Trace] {
        let req = Request { mode, ..trace("a") };
        let plain = dawn.query(&req).unwrap();
        let (resp, tel) = dawn.query_with_telemetry(&req).unwrap();
        assert_eq!(resp, plain);
        assert_reconciled(&resp, &tel, mode, AnchorKind::Id);
        assert_eq!(tel.selection_outcome, SelectionOutcome::ExactId);
        assert_eq!(tel.candidates_ranked, 0);
        assert_eq!(tel.components_considered, 0);
        assert_eq!(tel.question_components_matched, 0);
        assert!(!tel.fallback_used);
        assert_eq!(tel.gap, None);
    }

    // 2. NoMatch for both ID and Text anchors.
    for req in [
        trace("absent"),
        text_request(Mode::Search, "nonexistent"),
        text_request(Mode::Trace, "nonexistent"),
    ] {
        let mode = req.mode;
        let anchor_kind = match req.anchor {
            Anchor::Id(_) => AnchorKind::Id,
            Anchor::Text(_) => AnchorKind::Text,
        };
        let (resp, tel) = dawn.query_with_telemetry(&req).unwrap();
        assert_eq!(resp, dawn.query(&req).unwrap());
        assert_reconciled(&resp, &tel, mode, anchor_kind);
        assert_eq!(tel.selection_outcome, SelectionOutcome::NoMatch);
        assert_eq!(tel.candidates_ranked, 0);
        assert_eq!(tel.components_considered, 0);
        assert_eq!(tel.question_components_matched, 0);
        assert_eq!(tel.gap, Some(QueryGap::NoMatch));
        assert!(!tel.fallback_used);
    }

    // 3. SearchCandidates: literal ranked + punctuation fallback (`fallback_used: true`).
    let fallback_snap = replay(&[
        Record::Event {
            event: Box::new(item("n1", Kind::Note, "Use ochre?")),
        },
        Record::Event {
            event: Box::new(item("n2", Kind::Note, "Cobalt glaze notes")),
        },
    ]);
    let (resp_lit, tel_lit) = fallback_snap
        .query_with_telemetry(&text_request(Mode::Search, "cobalt"))
        .unwrap();
    assert_reconciled(&resp_lit, &tel_lit, Mode::Search, AnchorKind::Text);
    assert_eq!(
        tel_lit.selection_outcome,
        SelectionOutcome::SearchCandidates
    );
    assert_eq!(tel_lit.candidates_ranked, 1);
    assert!(!tel_lit.fallback_used);

    let (resp_fb, tel_fb) = fallback_snap
        .query_with_telemetry(&text_request(Mode::Search, "ochre"))
        .unwrap();
    assert_reconciled(&resp_fb, &tel_fb, Mode::Search, AnchorKind::Text);
    assert_eq!(tel_fb.selection_outcome, SelectionOutcome::SearchCandidates);
    assert_eq!(tel_fb.candidates_ranked, 1);
    assert_eq!(tel_fb.evidence_count, 1);
    assert!(tel_fb.fallback_used);
    assert_eq!(tel_fb.gap, None);

    // 4. UniqueQuestion with multi-hit component + non-question distractor + lower question component.
    let mut win_r = item("a_win", Kind::Reply, "satin finish");
    win_r.reply_to = Some("q_win".into());
    let mut low_r = item("a_low", Kind::Reply, "matte clay");
    low_r.reply_to = Some("q_low".into());
    let multi = replay(&[
        Record::Event {
            event: Box::new(item("n_dist", Kind::Note, "indigo rim satin finish note")),
        },
        Record::Event {
            event: Box::new(item("q_win", Kind::Question, "indigo rim choice")),
        },
        Record::Event {
            event: Box::new(win_r),
        },
        direct_owner("a_win", 2),
        Record::Event {
            event: Box::new(item("q_low", Kind::Question, "indigo lid")),
        },
        Record::Event {
            event: Box::new(low_r),
        },
        direct_owner("a_low", 2),
    ]);
    let (resp_uq, tel_uq) = multi
        .query_with_telemetry(&text_request(Mode::Trace, "indigo rim satin finish"))
        .unwrap();
    assert_reconciled(&resp_uq, &tel_uq, Mode::Trace, AnchorKind::Text);
    assert_eq!(tel_uq.scanned_rows, 5);
    assert_eq!(tel_uq.candidates_ranked, 4);
    assert_eq!(tel_uq.components_considered, 3);
    assert_eq!(tel_uq.question_components_matched, 2);
    assert_eq!(tel_uq.selection_outcome, SelectionOutcome::UniqueQuestion);
    assert_eq!(tel_uq.status, Status::Supported);
    assert_eq!(tel_uq.gap, None);
    assert!(tel_uq.complete);
    assert!(!tel_uq.fallback_used);

    // 5. AmbiguousQuestionTie (`AmbiguousMatch`).
    let tied = replay(&[
        Record::Event {
            event: Box::new(item("n1", Kind::Note, "indigo rim summary")),
        },
        Record::Event {
            event: Box::new(item("q1", Kind::Question, "indigo rim bowl")),
        },
        Record::Event {
            event: Box::new(item("q2", Kind::Question, "indigo rim plate")),
        },
    ]);
    let (resp_tie, tel_tie) = tied
        .query_with_telemetry(&text_request(Mode::Trace, "indigo rim"))
        .unwrap();
    assert_reconciled(&resp_tie, &tel_tie, Mode::Trace, AnchorKind::Text);
    assert_eq!(tel_tie.candidates_ranked, 3);
    assert_eq!(tel_tie.components_considered, 3);
    assert_eq!(tel_tie.question_components_matched, 2);
    assert_eq!(
        tel_tie.selection_outcome,
        SelectionOutcome::AmbiguousQuestionTie
    );
    assert_eq!(tel_tie.gap, Some(QueryGap::AmbiguousMatch));
    assert_eq!(
        (
            tel_tie.reads,
            tel_tie.evidence_bytes,
            tel_tie.evidence_count
        ),
        (1, 2, 0)
    );

    // 6. FallbackNonQuestion (`MissingQuestion`).
    let notes_only = replay(&[
        Record::Event {
            event: Box::new(item("n1", Kind::Note, "indigo rim")),
        },
        Record::Event {
            event: Box::new(item("n2", Kind::Note, "indigo rim")),
        },
    ]);
    let (resp_nq, tel_nq) = notes_only
        .query_with_telemetry(&text_request(Mode::Trace, "indigo rim"))
        .unwrap();
    assert_reconciled(&resp_nq, &tel_nq, Mode::Trace, AnchorKind::Text);
    assert_eq!(tel_nq.candidates_ranked, 2);
    assert_eq!(tel_nq.components_considered, 2);
    assert_eq!(tel_nq.question_components_matched, 0);
    assert_eq!(
        tel_nq.selection_outcome,
        SelectionOutcome::FallbackNonQuestion
    );
    assert_eq!(tel_nq.gap, Some(QueryGap::MissingQuestion));
    assert!(!tel_nq.fallback_used);

    // 7. Remaining QueryGap variants: ReadLimit, ByteLimit, MissingEvidence, AmbiguousQuestion,
    //    NoDirectReply, InvalidPrecedence.
    let water = replay(&records(WATER));
    let (resp_rl, tel_rl) = water
        .query_with_telemetry(&Request {
            max_reads: 1,
            ..trace("q")
        })
        .unwrap();
    assert_reconciled(&resp_rl, &tel_rl, Mode::Trace, AnchorKind::Id);
    assert_eq!(tel_rl.gap, Some(QueryGap::ReadLimit));

    let (resp_bl, tel_bl) = water
        .query_with_telemetry(&Request {
            max_bytes: 2,
            ..trace("q")
        })
        .unwrap();
    assert_reconciled(&resp_bl, &tel_bl, Mode::Trace, AnchorKind::Id);
    assert_eq!(tel_bl.gap, Some(QueryGap::ByteLimit));

    let mut missing_ev = replay(&records(WATER));
    missing_ev.apply(&[withdraw("b")]).unwrap();
    let (resp_me, tel_me) = missing_ev.query_with_telemetry(&trace("a")).unwrap();
    assert_reconciled(&resp_me, &tel_me, Mode::Trace, AnchorKind::Id);
    assert_eq!(tel_me.gap, Some(QueryGap::MissingEvidence));

    let mut q2 = item("q2", Kind::Question, "Second question");
    q2.cites = vec!["q1".into()];
    let amb_q = replay(&[
        Record::Event {
            event: Box::new(item("q1", Kind::Question, "First question")),
        },
        Record::Event {
            event: Box::new(q2),
        },
    ]);
    let (resp_aq, tel_aq) = amb_q.query_with_telemetry(&trace("q1")).unwrap();
    assert_reconciled(&resp_aq, &tel_aq, Mode::Trace, AnchorKind::Id);
    assert_eq!(tel_aq.gap, Some(QueryGap::AmbiguousQuestion));

    let no_reply = replay(&[Record::Event {
        event: Box::new(item("q1", Kind::Question, "Unanswered?")),
    }]);
    let (resp_nr, tel_nr) = no_reply.query_with_telemetry(&trace("q1")).unwrap();
    assert_reconciled(&resp_nr, &tel_nr, Mode::Trace, AnchorKind::Id);
    assert_eq!(tel_nr.gap, Some(QueryGap::NoDirectReply));

    let mut bad_replace = item("r1", Kind::Reply, "Switch");
    bad_replace.reply_to = Some("q1".into());
    bad_replace.supersedes = Some("n1".into());
    let inv_prec = replay(&[
        Record::Event {
            event: Box::new(item("q1", Kind::Question, "Which finish?")),
        },
        Record::Event {
            event: Box::new(item("n1", Kind::Note, "Not a reply")),
        },
        Record::Event {
            event: Box::new(bad_replace),
        },
        direct_owner("r1", 2),
    ]);
    let (resp_ip, tel_ip) = inv_prec.query_with_telemetry(&trace("q1")).unwrap();
    assert_reconciled(&resp_ip, &tel_ip, Mode::Trace, AnchorKind::Id);
    assert_eq!(tel_ip.gap, Some(QueryGap::InvalidPrecedence));

    // 8. Errors match Snapshot::query.
    let mut stale = trace("a");
    stale.expected_generation = Some("0".repeat(64));
    assert_eq!(
        dawn.query_with_telemetry(&stale),
        Err(Error::StaleGeneration)
    );
    let invalid = Request {
        max_reads: 0,
        ..trace("a")
    };
    assert_eq!(
        dawn.query_with_telemetry(&invalid),
        Err(Error::InvalidQuery)
    );
}

#[test]
fn blocked_node_followed_by_budget_stop_keeps_response_and_telemetry_gap_reconciled() {
    let mut snapshot = replay(&records(WATER));
    snapshot.apply(&[withdraw("b")]).unwrap();

    // Baseline: full traversal sees blocked node `a` then `q`, reporting MissingEvidence.
    let (full_resp, full_tel) = snapshot.query_with_telemetry(&trace("a")).unwrap();
    assert_reconciled(&full_resp, &full_tel, Mode::Trace, AnchorKind::Id);
    assert_eq!(full_resp.evidence.len(), 2);
    assert_eq!(full_resp.gap.as_deref(), Some("missing_evidence"));
    assert_eq!(full_tel.gap, Some(QueryGap::MissingEvidence));

    // ReadLimit after seeing blocked node `a` overwrites MissingEvidence in both Response and QueryTelemetry.
    let (rl_resp, rl_tel) = snapshot
        .query_with_telemetry(&Request {
            max_reads: 2,
            ..trace("a")
        })
        .unwrap();
    assert_reconciled(&rl_resp, &rl_tel, Mode::Trace, AnchorKind::Id);
    assert_eq!(rl_resp.evidence.len(), 1);
    assert_eq!(rl_resp.evidence[0].event.id, "a");
    assert_eq!(rl_resp.gap.as_deref(), Some("read_limit"));
    assert_eq!(rl_tel.gap, Some(QueryGap::ReadLimit));

    // ByteLimit after seeing blocked node `a` overwrites MissingEvidence in both Response and QueryTelemetry.
    let only_a_bytes = serde_json::to_vec(&full_resp.evidence[..1]).unwrap().len();
    let (bl_resp, bl_tel) = snapshot
        .query_with_telemetry(&Request {
            max_bytes: only_a_bytes,
            ..trace("a")
        })
        .unwrap();
    assert_reconciled(&bl_resp, &bl_tel, Mode::Trace, AnchorKind::Id);
    assert_eq!(bl_resp.evidence.len(), 1);
    assert_eq!(bl_resp.evidence[0].event.id, "a");
    assert_eq!(bl_resp.work.reads, 3);
    assert_eq!(bl_resp.gap.as_deref(), Some("byte_limit"));
    assert_eq!(bl_tel.gap, Some(QueryGap::ByteLimit));
}
