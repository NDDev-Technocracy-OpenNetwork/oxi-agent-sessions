use super::*;
use std::cmp::Reverse;
use std::collections::VecDeque;

// View has already resolved all visible links, including mirror_of, to
// origins. Keep mirrors addressable without inheriting their witnesses.
fn origin<'a>(view: &'a View, id: &str) -> Option<&'a str> {
    let event = &view.rows.get(id)?.event;
    Some(event.mirror_of.as_deref().unwrap_or(&event.id))
}

fn originals<'a>(view: &'a View<'_>) -> impl Iterator<Item = &'a Event> {
    view.rows
        .values()
        .map(|row| row.event.as_ref())
        .filter(|event| event.mirror_of.is_none())
}

fn candidates<'a>(view: &'a View, request: &Request) -> Vec<&'a str> {
    let query = match &request.anchor {
        Anchor::Id(id) => return origin(view, id).into_iter().collect(),
        Anchor::Text(text) => text,
    };
    let word = query.trim();
    let allow_fallback = request.mode == Mode::Search
        && !word.is_empty()
        && word.bytes().all(|b| b.is_ascii_alphabetic());
    let text = query.to_lowercase();
    let terms: BTreeSet<_> = text.split_whitespace().collect();
    let mut ranked = Vec::new();
    let mut fallback = Vec::new();
    for event in originals(view) {
        let content = event.text.to_lowercase();
        let score = content
            .split_whitespace()
            .filter(|term| terms.contains(*term))
            .collect::<BTreeSet<_>>()
            .len();
        if score > 0 {
            ranked.push((Reverse(score), event.id.as_str()));
        } else if allow_fallback
            && ranked.is_empty()
            && fallback.len() < 2
            && event.text.split_whitespace().any(|token| {
                token
                    .strip_suffix(['.', ',', '!', '?'])
                    .is_some_and(|stem| stem.eq_ignore_ascii_case(word))
            })
        {
            // Keep at most two original IDs. A second makes the fallback ambiguous.
            fallback.push(event.id.as_str());
        }
    }
    if ranked.is_empty() && fallback.len() == 1 {
        return fallback;
    }
    ranked.sort_unstable();
    ranked.into_iter().map(|(_, id)| id).collect()
}

fn links<'a>(view: &'a View<'_>) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
    let mut edges = BTreeMap::<&str, BTreeSet<&str>>::new();
    for event in originals(view) {
        let id = event.id.as_str();
        for target in event
            .reply_to
            .iter()
            .chain(&event.cites)
            .chain(&event.corrects)
            .chain(&event.supersedes)
        {
            edges.entry(id).or_default().insert(target);
            edges.entry(target).or_default().insert(id);
        }
    }
    edges
}

pub(super) fn evaluate(view: &View, request: &Request, generation: &str) -> Response {
    let mut response = Response {
        schema: 1,
        generation: generation.to_owned(),
        status: match request.mode {
            Mode::Search => Status::Candidates,
            Mode::Trace => Status::Unknown,
        },
        current: None,
        complete: false,
        gap: None,
        evidence: Vec::new(),
        work: Work {
            reads: 1,
            evidence_bytes: 2,
            scanned: view.rows.len(),
        },
    };
    let mut hits = candidates(view, request);
    if hits.is_empty() {
        response.gap = Some("no_match".into());
        return response;
    }

    let mut seen = BTreeSet::new();
    let edges = if request.mode == Mode::Trace {
        hits.truncate(1);
        seen.insert(hits[0]);
        links(view)
    } else {
        BTreeMap::new()
    };
    let mut queue = VecDeque::from(hits);
    let blocked: BTreeSet<_> = view
        .blocked
        .iter()
        .filter_map(|id| origin(view, id))
        .collect();
    while let Some(id) = queue.pop_front() {
        if response.work.reads >= request.max_reads {
            response.gap = Some("read_limit".into());
            return response;
        }
        // Charge the attempted read even when this citation does not fit.
        response.work.reads += 1;
        let citation = view.rows[id].materialize();
        let encoded =
            serde_json::to_vec(&citation).expect("citation has only JSON-compatible fields");
        let added = encoded.len() + usize::from(!response.evidence.is_empty());
        if response.work.evidence_bytes + added > request.max_bytes {
            response.gap = Some("byte_limit".into());
            return response;
        }
        response.work.evidence_bytes += added;
        response.evidence.push(citation);
        if blocked.contains(id) {
            response.gap = Some("missing_evidence".into());
        }
        if let Some(neighbors) = edges.get(id) {
            for &neighbor in neighbors {
                if seen.insert(neighbor) {
                    queue.push_back(neighbor);
                }
            }
        }
    }
    response.complete = response.gap.is_none();
    if response.complete && request.mode == Mode::Trace {
        decide(&mut response);
    }
    response
}

// Only a complete trace can reach this step. The ranking has no role here.
fn decide(response: &mut Response) {
    let mut questions = response
        .evidence
        .iter()
        .filter(|row| row.event.kind == Kind::Question);
    let Some(question) = questions.next() else {
        response.gap = Some("missing_question".into());
        return;
    };
    if questions.next().is_some() {
        response.gap = Some("ambiguous_question".into());
        return;
    }

    let mut answers = BTreeMap::new();
    for row in &response.evidence {
        let event = &row.event;
        if event.kind == Kind::Reply
            && row.actor == Actor::Owner
            && row.delivery == Delivery::Direct
            && row.witnessed_at.is_some()
            && event.reply_to.as_deref() == Some(question.event.id.as_str())
        {
            answers.insert(
                event.id.as_str(),
                [event.corrects.as_deref(), event.supersedes.as_deref()],
            );
        }
    }
    if answers.is_empty() {
        response.gap = Some("no_direct_reply".into());
        return;
    }

    // Edges point from a replacement to the answer it retires. Peel off
    // unretired answers to detect cycles even behind a single apparent winner.
    let mut incoming: BTreeMap<_, _> = answers.keys().map(|&id| (id, 0usize)).collect();
    for &target in answers.values().flatten().flatten() {
        let Some(count) = incoming.get_mut(target) else {
            // An explicit replacement needs an eligible answer on both ends.
            response.gap = Some("invalid_precedence".into());
            return;
        };
        *count += 1;
    }
    let mut ready: Vec<_> = incoming
        .iter()
        .filter_map(|(&id, &count)| (count == 0).then_some(id))
        .collect();
    if ready.len() != 1 {
        response.status = Status::Conflict;
        return;
    }
    let current = ready[0];
    let mut processed = 0;
    while let Some(id) = ready.pop() {
        processed += 1;
        for &target in answers[id].iter().flatten() {
            let count = incoming
                .get_mut(target)
                .expect("validated replacement target");
            *count -= 1;
            if *count == 0 {
                ready.push(target);
            }
        }
    }
    if processed == answers.len() {
        response.status = Status::Supported;
        response.current = Some(current.to_owned());
    } else {
        response.status = Status::Conflict;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, kind: Kind, text: &str) -> Citation {
        Citation {
            event: Event {
                id: id.into(),
                source: "studio".into(),
                native: id.into(),
                revision: 1,
                project: "prints".into(),
                scope: "proof".into(),
                kind,
                role: "user".into(),
                effective: 1,
                seen: 1,
                text: text.into(),
                reply_to: (kind == Kind::Reply).then(|| "q".into()),
                cites: Vec::new(),
                corrects: None,
                supersedes: None,
                mirror_of: None,
            },
            actor: Actor::Owner,
            delivery: Delivery::Direct,
            witnessed_at: Some(1),
            start: 0,
            end: text.len(),
            sha256: digest(text.as_bytes()),
        }
    }

    fn view(rows: impl IntoIterator<Item = Citation>) -> View<'static> {
        View {
            rows: rows
                .into_iter()
                .map(|row| {
                    (
                        row.event.id.clone(),
                        Visible {
                            event: Cow::Owned(row.event),
                            actor: row.actor,
                            delivery: row.delivery,
                            witnessed_at: row.witnessed_at,
                        },
                    )
                })
                .collect(),
            blocked: BTreeSet::new(),
        }
    }

    fn trace(id: &str) -> Request {
        Request {
            mode: Mode::Trace,
            anchor: Anchor::Id(id.into()),
            project: "prints".into(),
            scope: "proof".into(),
            valid_at: u64::MAX,
            known_at: u64::MAX,
            max_reads: 6,
            max_bytes: 8192,
            expected_generation: None,
        }
    }

    fn ids(response: &Response) -> Vec<&str> {
        response
            .evidence
            .iter()
            .map(|row| row.event.id.as_str())
            .collect()
    }

    fn search_text(text: &str) -> Request {
        Request {
            mode: Mode::Search,
            anchor: Anchor::Text(text.into()),
            ..trace("q")
        }
    }

    #[test]
    fn a_single_mark_can_recover_one_original_without_changing_its_bytes() {
        for mark in ['.', ',', '!', '?'] {
            let text = format!("Blend Ochre{mark} then ochre{mark}");
            let mut copy = row("copy", Kind::Note, &text);
            copy.event.mirror_of = Some("paint".into());
            let data = view([copy, row("paint", Kind::Note, &text)]);
            let result = evaluate(&data, &search_text("  OCHRE  "), "g");
            assert_eq!(ids(&result), ["paint"]);
            assert_eq!(result.status, Status::Candidates);
            assert_eq!(result.current, None);
            assert_eq!(result.work.scanned, 2);
            assert_eq!(result.work.reads, 2);
            let citation = &result.evidence[0];
            assert_eq!(citation.event.text, text);
            assert_eq!((citation.start, citation.end), (0, text.len()));
            assert_eq!(citation.sha256, digest(text.as_bytes()));
        }
    }

    #[test]
    fn literal_ranks_win_and_two_punctuated_originals_cannot_break_a_tie() {
        let request = search_text("stencil");
        let a = row("a", Kind::Note, "stencil!");
        let b = row("b", Kind::Note, "stencil.");
        let data = view([a.clone(), b.clone()]);
        let result = evaluate(&data, &request, "g");
        assert_eq!(result.gap.as_deref(), Some("no_match"));
        assert!(result.evidence.is_empty());
        let data = view([
            a,
            b,
            row("z", Kind::Note, "STENCIL"),
            row("y", Kind::Note, "stencil stencil"),
        ]);
        assert_eq!(ids(&evaluate(&data, &request, "g")), ["y", "z"]);
        assert_eq!(ids(&evaluate(&data, &search_text("stencil!"), "g")), ["a"]);
    }

    #[test]
    fn fallback_never_splits_compound_tokens_or_changes_the_query() {
        let data = view([row(
            "a",
            Kind::Note,
            "sunrise. mid-rise. sun/rise. v1.4, dye_3! rise!! rise… Kelp? blue?",
        )]);
        for query in [
            "rise",
            "mid-rise",
            "1",
            "v1.4",
            "dye_3",
            "kelp",
            "blue!",
            "blue blue",
            "blue sky",
        ] {
            let result = evaluate(&data, &search_text(query), "g");
            assert_eq!(result.gap.as_deref(), Some("no_match"), "{query}");
        }
    }

    #[test]
    fn fallback_obeys_both_budgets_and_cannot_seed_a_trace() {
        let data = view([
            row("q", Kind::Question, "Use charcoal?"),
            row("r", Kind::Reply, "Yes"),
        ]);
        let mut request = search_text("charcoal");
        request.max_reads = 1;
        let read = evaluate(&data, &request, "g");
        assert_eq!(read.gap.as_deref(), Some("read_limit"));
        assert_eq!(read.work.reads, 1);
        assert!(read.evidence.is_empty());
        request.max_reads = 6;
        request.max_bytes = 2;
        let bytes = evaluate(&data, &request, "g");
        assert_eq!(bytes.gap.as_deref(), Some("byte_limit"));
        assert_eq!((bytes.work.reads, bytes.work.evidence_bytes), (2, 2));
        assert!(bytes.evidence.is_empty());
        let traced = evaluate(
            &data,
            &Request {
                mode: Mode::Trace,
                ..search_text("charcoal")
            },
            "g",
        );
        assert_eq!(traced.gap.as_deref(), Some("no_match"));
        assert_eq!(traced.status, Status::Unknown);
        assert_eq!(
            evaluate(&data, &trace("q"), "g").current.as_deref(),
            Some("r")
        );
    }

    #[test]
    fn search_ranks_distinct_terms_and_trace_uses_only_the_first_component() {
        let mut copy = row("copy", Kind::Question, "Which Ink COLOR");
        copy.event.mirror_of = Some("q".into());
        let data = view([
            row("z", Kind::Note, "Color ink"),
            row("a", Kind::Reply, "Blue ink ink ink"),
            row("b", Kind::Note, "Inkwells"),
            row("q", Kind::Question, "Which Ink COLOR"),
            copy,
        ]);
        let mut request = Request {
            mode: Mode::Search,
            anchor: Anchor::Text("ink\tINK color".into()),
            ..trace("q")
        };
        let search = evaluate(&data, &request, "g");
        assert_eq!(ids(&search), ["q", "z", "a"]);
        assert_eq!(search.work.scanned, 5);
        assert_eq!(search.status, Status::Candidates);
        assert_eq!(search.current, None);

        request.mode = Mode::Trace;
        let result = evaluate(&data, &request, "g");
        assert_eq!(ids(&result), ["q", "a"]);
        assert_eq!(result.status, Status::Supported);
        assert_eq!(result.current.as_deref(), Some("a"));
    }

    #[test]
    fn mirror_anchors_and_links_resolve_to_origins() {
        let mut question_copy = row("x", Kind::Question, "Which ink?");
        question_copy.event.mirror_of = Some("q".into());
        let mut answer = row("a", Kind::Reply, "Black");
        answer.event.reply_to = Some("x".into());
        let mut copy = row("m", Kind::Reply, "Black");
        copy.event.reply_to = Some("x".into());
        copy.event.mirror_of = Some("a".into());
        let mut second_copy = row("n", Kind::Reply, "Black");
        second_copy.event.reply_to = Some("x".into());
        second_copy.event.mirror_of = Some("m".into());
        let mut change = row("b", Kind::Reply, "Blue");
        change.event.supersedes = Some("m".into());
        let mut records = vec![];
        for citation in [
            row("q", Kind::Question, "Which ink?"),
            question_copy,
            answer,
            copy,
            second_copy,
            change,
        ] {
            records.push(Record::Event {
                event: Box::new(citation.event),
            });
        }
        for id in ["a", "b"] {
            records.push(Record::Witness {
                id: id.into(),
                actor: Actor::Owner,
                delivery: Delivery::Direct,
                seen: 1,
            });
        }
        let mut snapshot = Snapshot::default();
        snapshot.apply(&records).unwrap();
        let mut request = trace("n");
        request.mode = Mode::Search;
        assert_eq!(ids(&snapshot.query(&request).unwrap()), ["a"]);
        let result = snapshot.query(&trace("n")).unwrap();
        assert_eq!(ids(&result), ["a", "b", "q"]);
        assert_eq!(result.evidence[0].event.reply_to.as_deref(), Some("q"));
        assert_eq!(result.evidence[1].event.supersedes.as_deref(), Some("a"));
        assert_eq!(result.status, Status::Supported);
        assert_eq!(result.current.as_deref(), Some("b"));
        assert_eq!(result.work.reads, 4);

        snapshot
            .apply(&[Record::Withdraw { id: "b".into() }])
            .unwrap();
        let result = snapshot.query(&trace("q")).unwrap();
        assert_eq!(ids(&result), ["q", "a"]);
        assert!(!result.complete);
        assert_eq!(result.status, Status::Unknown);
        assert!(result.gap.is_some() && result.current.is_none());
    }

    #[test]
    fn materialization_starts_only_after_a_read_is_charged() {
        let records: Vec<Record> = include_str!("../fixtures/fire.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let mut snapshot = Snapshot::default();
        snapshot.apply(&records).unwrap();
        for mode in [Mode::Search, Mode::Trace] {
            for (reads, bytes, attempts) in [(1, 8192, 0), (2, 2, 1), (2, 8192, 1)] {
                let request = Request {
                    project: "glaze".into(),
                    scope: "kiln".into(),
                    mode,
                    max_reads: reads,
                    max_bytes: bytes,
                    ..trace("j")
                };
                MATERIALIZED.set(0);
                let result = snapshot.query(&request).unwrap();
                assert_eq!(result.work.scanned, 6);
                assert_eq!(MATERIALIZED.get(), attempts);
                assert_eq!(result.work.reads, attempts + 1);
                if attempts == 0 || bytes == 2 {
                    assert!(result.evidence.is_empty());
                }
            }
        }
    }

    #[test]
    fn an_empty_lookup_does_not_retry_or_echo_the_anchor() {
        let data = view([row("q", Kind::Question, "Which ink?")]);
        let mut request = trace("absent");
        for anchor in [Anchor::Id("absent".into()), Anchor::Text("absent".into())] {
            request.anchor = anchor;
            let result = evaluate(&data, &request, "g");
            assert_eq!(result.status, Status::Unknown);
            assert!(result.evidence.is_empty() && !result.complete);
            assert_eq!(result.gap.as_deref(), Some("no_match"));
            assert_eq!(result.work.reads, 1);
            assert_eq!(result.work.evidence_bytes, 2);
        }
    }

    #[test]
    fn mirror_witness_cannot_promote_an_unwitnessed_reply() {
        let mut answer = row("a", Kind::Reply, "Green");
        answer.actor = Actor::Unknown;
        answer.delivery = Delivery::Unknown;
        answer.witnessed_at = None;
        let mut copy = row("m", Kind::Reply, "Green");
        copy.event.mirror_of = Some("a".into());
        let data = view([row("q", Kind::Question, "Which ink?"), answer, copy]);
        let result = evaluate(&data, &trace("m"), "g");
        assert_eq!(ids(&result), ["a", "q"]);
        assert!(result.complete && result.gap.is_some());
        assert_eq!(result.status, Status::Unknown);
        assert_eq!(result.current, None);
    }

    #[test]
    fn ineligible_targets_prevent_a_supported_replacement() {
        let mut relay = row("a", Kind::Reply, "Red");
        relay.delivery = Delivery::Relay;
        let mut agent = row("a", Kind::Reply, "Red");
        agent.actor = Actor::Agent;
        let mut unrelated = row("a", Kind::Reply, "Red");
        unrelated.event.reply_to = Some("other".into());
        for target in [row("a", Kind::Note, "Red"), relay, agent, unrelated] {
            for correction in [true, false] {
                let mut change = row("b", Kind::Reply, "Blue");
                if correction {
                    change.event.corrects = Some("a".into());
                } else {
                    change.event.supersedes = Some("a".into());
                }
                let data = view([
                    row("q", Kind::Question, "Which ink?"),
                    row("other", Kind::Question, "Which paper?"),
                    target.clone(),
                    change,
                ]);
                let result = evaluate(&data, &trace("b"), "g");
                assert_eq!(result.status, Status::Unknown);
                assert!(result.current.is_none() && result.gap.is_some());
            }
        }
    }

    #[test]
    fn a_relay_cannot_retire_a_direct_reply() {
        let mut relay = row("b", Kind::Reply, "White");
        relay.delivery = Delivery::Relay;
        relay.event.corrects = Some("a".into());
        let data = view([
            row("q", Kind::Question, "Which ink?"),
            row("a", Kind::Reply, "Black"),
            relay,
        ]);
        let result = evaluate(&data, &trace("b"), "g");
        assert_eq!(ids(&result), ["b", "a", "q"]);
        assert_eq!(result.current.as_deref(), Some("a"));
    }

    #[test]
    fn a_single_unretired_reply_does_not_hide_a_cycle() {
        let mut first = row("a", Kind::Reply, "Red");
        first.event.corrects = Some("b".into());
        let mut second = row("b", Kind::Reply, "Blue");
        second.event.supersedes = Some("a".into());
        let mut last = row("c", Kind::Reply, "White");
        last.event.supersedes = Some("b".into());
        let data = view([row("q", Kind::Question, "Which ink?"), first, second, last]);
        let result = evaluate(&data, &trace("c"), "g");
        assert_eq!(result.status, Status::Conflict);
        assert!(result.complete && result.current.is_none());
    }

    #[test]
    fn a_budget_stop_costs_only_attempted_reads_and_never_supports_a_prefix() {
        let data = view([
            row("q", Kind::Question, "Which \"ink\"?\n"),
            row("a", Kind::Reply, "Café"),
            row("b", Kind::Reply, "Black"),
        ]);
        let mut request = trace("q");
        request.max_reads = 4;
        let full = evaluate(&data, &request, "g");
        let bytes = serde_json::to_vec(&full.evidence).unwrap().len();
        assert_eq!(full.work.evidence_bytes, bytes);
        assert_eq!(full.status, Status::Conflict);
        request.max_bytes = bytes;
        assert_eq!(evaluate(&data, &request, "g"), full);

        for (max_reads, max_bytes, reads, count) in [
            (1, bytes, 1, 0),
            (3, bytes, 3, 2),
            (4, 2, 2, 0),
            (4, bytes - 1, 4, 2),
        ] {
            request.max_reads = max_reads;
            request.max_bytes = max_bytes;
            let result = evaluate(&data, &request, "g");
            assert_eq!(result.status, Status::Unknown);
            assert!(!result.complete && result.gap.is_some() && result.current.is_none());
            assert_eq!(result.work.reads, reads);
            assert_eq!(result.evidence, full.evidence[..count]);
            assert_eq!(
                result.work.evidence_bytes,
                serde_json::to_vec(&result.evidence).unwrap().len()
            );
        }
    }
}
