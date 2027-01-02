use super::*;
use std::cmp::{Ordering, Reverse};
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

struct TextHit<'a> {
    id: &'a str,
    terms: Vec<usize>,
}

enum TextMatch<'a> {
    Ranked {
        hits: Vec<TextHit<'a>>,
        seen_term: Vec<usize>,
        stamp: usize,
    },
    Fallback(&'a str),
    Empty,
}

enum TraceSeed<'a> {
    UniqueQuestion(&'a str),
    FallbackNonQuestion(&'a str),
    Ambiguous,
}

struct TraceSeedSelection<'a> {
    seed: TraceSeed<'a>,
    components_considered: usize,
    question_components_matched: usize,
}

struct SelectionStats {
    candidates_ranked: usize,
    components_considered: usize,
    question_components_matched: usize,
    outcome: SelectionOutcome,
    fallback_used: bool,
}

fn match_text<'a>(
    view: &'a View<'_>,
    query: &str,
    allow_punctuation_fallback: bool,
) -> TextMatch<'a> {
    let word = query.trim();
    let allow_fallback = allow_punctuation_fallback
        && !word.is_empty()
        && word.bytes().all(|b| b.is_ascii_alphabetic());
    let text = query.to_lowercase();
    let mut terms = BTreeMap::<&str, usize>::new();
    for term in text.split_whitespace() {
        let next = terms.len();
        terms.entry(term).or_insert(next);
    }
    let mut seen_term = vec![0usize; terms.len()];
    let mut stamp = 0usize;
    let mut hits = Vec::new();
    let mut fallback = Vec::new();
    for event in originals(view) {
        stamp += 1;
        let content = event.text.to_lowercase();
        let mut matched = Vec::new();
        for token in content.split_whitespace() {
            if let Some(&index) = terms.get(token)
                && seen_term[index] != stamp
            {
                seen_term[index] = stamp;
                matched.push(index);
            }
        }
        if !matched.is_empty() {
            hits.push(TextHit {
                id: event.id.as_str(),
                terms: matched,
            });
        } else if allow_fallback
            && hits.is_empty()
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
    if hits.is_empty() {
        return match fallback.as_slice() {
            [only] => TextMatch::Fallback(only),
            _ => TextMatch::Empty,
        };
    }
    hits.sort_unstable_by_key(|hit| (Reverse(hit.terms.len()), hit.id));
    TextMatch::Ranked {
        hits,
        seen_term,
        stamp,
    }
}

fn select_trace_seed<'a>(
    view: &'a View<'_>,
    edges: &BTreeMap<&'a str, BTreeSet<&'a str>>,
    hits: &[TextHit<'a>],
    seen_term: &mut [usize],
    mut stamp: usize,
) -> TraceSeedSelection<'a> {
    let hit_terms: BTreeMap<&'a str, &[usize]> = hits
        .iter()
        .map(|hit| (hit.id, hit.terms.as_slice()))
        .collect();
    let mut visited = BTreeSet::<&'a str>::new();
    let mut bfs = VecDeque::<&'a str>::new();
    let mut best_rank: Option<(usize, usize)> = None;
    let mut best_seed: Option<&'a str> = None;
    let mut tied = false;
    let mut components_considered = 0usize;
    let mut question_components_matched = 0usize;

    for hit in hits {
        if !visited.insert(hit.id) {
            continue;
        }
        components_considered += 1;
        stamp += 1;
        let mut has_question = false;
        let mut component_terms = 0usize;
        let mut best_single = 0usize;
        let mut seed = hit.id;
        bfs.push_back(hit.id);
        while let Some(node) = bfs.pop_front() {
            if let Some(row) = view.rows.get(node)
                && row.event.mirror_of.is_none()
                && row.event.kind == Kind::Question
            {
                has_question = true;
            }
            if let Some(&matched) = hit_terms.get(node) {
                let score = matched.len();
                if score > best_single || (score == best_single && node < seed) {
                    best_single = score;
                    seed = node;
                }
                for &term in matched {
                    if seen_term[term] != stamp {
                        seen_term[term] = stamp;
                        component_terms += 1;
                    }
                }
            }
            if let Some(neighbors) = edges.get(node) {
                for &neighbor in neighbors {
                    if visited.insert(neighbor) {
                        bfs.push_back(neighbor);
                    }
                }
            }
        }
        if has_question {
            question_components_matched += 1;
            let rank = (component_terms, best_single);
            match best_rank.map(|current| rank.cmp(&current)) {
                Some(Ordering::Less) => {}
                Some(Ordering::Equal) => tied = true,
                None | Some(Ordering::Greater) => {
                    best_rank = Some(rank);
                    best_seed = Some(seed);
                    tied = false;
                }
            }
        }
    }

    let seed = if tied {
        TraceSeed::Ambiguous
    } else if let Some(seed) = best_seed {
        TraceSeed::UniqueQuestion(seed)
    } else {
        TraceSeed::FallbackNonQuestion(hits[0].id)
    };
    TraceSeedSelection {
        seed,
        components_considered,
        question_components_matched,
    }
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

#[cfg(test)]
pub(super) fn evaluate(view: &View, request: &Request, generation: &str) -> Response {
    evaluate_with_telemetry(view, request, generation).0
}

pub(super) fn evaluate_with_telemetry(
    view: &View,
    request: &Request,
    generation: &str,
) -> (Response, QueryTelemetry) {
    let anchor_kind = match request.anchor {
        Anchor::Id(_) => AnchorKind::Id,
        Anchor::Text(_) => AnchorKind::Text,
    };
    let finish = |mut response: Response, gap: Option<QueryGap>, selection: SelectionStats| {
        response.gap = gap.map(|g| g.as_str().to_owned());
        let telemetry = QueryTelemetry {
            schema: 1,
            mode: request.mode,
            anchor_kind,
            scanned_rows: response.work.scanned,
            candidates_ranked: selection.candidates_ranked,
            components_considered: selection.components_considered,
            question_components_matched: selection.question_components_matched,
            selection_outcome: selection.outcome,
            reads: response.work.reads,
            evidence_bytes: response.work.evidence_bytes,
            evidence_count: response.evidence.len(),
            status: response.status,
            gap,
            complete: response.complete,
            fallback_used: selection.fallback_used,
        };
        (response, telemetry)
    };
    let no_match = SelectionStats {
        candidates_ranked: 0,
        components_considered: 0,
        question_components_matched: 0,
        outcome: SelectionOutcome::NoMatch,
        fallback_used: false,
    };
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
    let (mut queue, mut seen, edges, selection) = match (&request.mode, &request.anchor) {
        (Mode::Search, Anchor::Id(id)) => {
            let Some(root) = origin(view, id) else {
                return finish(response, Some(QueryGap::NoMatch), no_match);
            };
            (
                VecDeque::from([root]),
                BTreeSet::new(),
                BTreeMap::new(),
                SelectionStats {
                    candidates_ranked: 0,
                    components_considered: 0,
                    question_components_matched: 0,
                    outcome: SelectionOutcome::ExactId,
                    fallback_used: false,
                },
            )
        }
        (Mode::Trace, Anchor::Id(id)) => {
            let Some(root) = origin(view, id) else {
                return finish(response, Some(QueryGap::NoMatch), no_match);
            };
            (
                VecDeque::from([root]),
                BTreeSet::from([root]),
                links(view),
                SelectionStats {
                    candidates_ranked: 0,
                    components_considered: 0,
                    question_components_matched: 0,
                    outcome: SelectionOutcome::ExactId,
                    fallback_used: false,
                },
            )
        }
        (Mode::Search, Anchor::Text(query)) => match match_text(view, query, true) {
            TextMatch::Empty => {
                return finish(response, Some(QueryGap::NoMatch), no_match);
            }
            TextMatch::Fallback(only) => (
                VecDeque::from([only]),
                BTreeSet::new(),
                BTreeMap::new(),
                SelectionStats {
                    candidates_ranked: 1,
                    components_considered: 0,
                    question_components_matched: 0,
                    outcome: SelectionOutcome::SearchCandidates,
                    fallback_used: true,
                },
            ),
            TextMatch::Ranked { hits, .. } => {
                let candidates_ranked = hits.len();
                (
                    hits.into_iter().map(|hit| hit.id).collect(),
                    BTreeSet::new(),
                    BTreeMap::new(),
                    SelectionStats {
                        candidates_ranked,
                        components_considered: 0,
                        question_components_matched: 0,
                        outcome: SelectionOutcome::SearchCandidates,
                        fallback_used: false,
                    },
                )
            }
        },
        (Mode::Trace, Anchor::Text(query)) => match match_text(view, query, false) {
            TextMatch::Empty | TextMatch::Fallback(_) => {
                return finish(response, Some(QueryGap::NoMatch), no_match);
            }
            TextMatch::Ranked {
                hits,
                mut seen_term,
                stamp,
            } => {
                let candidates_ranked = hits.len();
                let edges = links(view);
                let selected = select_trace_seed(view, &edges, &hits, &mut seen_term, stamp);
                match selected.seed {
                    TraceSeed::UniqueQuestion(seed) => (
                        VecDeque::from([seed]),
                        BTreeSet::from([seed]),
                        edges,
                        SelectionStats {
                            candidates_ranked,
                            components_considered: selected.components_considered,
                            question_components_matched: selected.question_components_matched,
                            outcome: SelectionOutcome::UniqueQuestion,
                            fallback_used: false,
                        },
                    ),
                    TraceSeed::FallbackNonQuestion(seed) => (
                        VecDeque::from([seed]),
                        BTreeSet::from([seed]),
                        edges,
                        SelectionStats {
                            candidates_ranked,
                            components_considered: selected.components_considered,
                            question_components_matched: selected.question_components_matched,
                            outcome: SelectionOutcome::FallbackNonQuestion,
                            fallback_used: false,
                        },
                    ),
                    TraceSeed::Ambiguous => {
                        return finish(
                            response,
                            Some(QueryGap::AmbiguousMatch),
                            SelectionStats {
                                candidates_ranked,
                                components_considered: selected.components_considered,
                                question_components_matched: selected.question_components_matched,
                                outcome: SelectionOutcome::AmbiguousQuestionTie,
                                fallback_used: false,
                            },
                        );
                    }
                }
            }
        },
    };
    let blocked: BTreeSet<_> = view
        .blocked
        .iter()
        .filter_map(|id| origin(view, id))
        .collect();
    let mut gap = None;
    while let Some(id) = queue.pop_front() {
        if response.work.reads >= request.max_reads {
            return finish(response, Some(QueryGap::ReadLimit), selection);
        }
        // Charge the attempted read even when this citation does not fit.
        response.work.reads += 1;
        let citation = view.rows[id].materialize();
        let encoded =
            serde_json::to_vec(&citation).expect("citation has only JSON-compatible fields");
        let added = encoded.len() + usize::from(!response.evidence.is_empty());
        if response.work.evidence_bytes + added > request.max_bytes {
            return finish(response, Some(QueryGap::ByteLimit), selection);
        }
        response.work.evidence_bytes += added;
        response.evidence.push(citation);
        if blocked.contains(id) {
            gap = Some(QueryGap::MissingEvidence);
        }
        if let Some(neighbors) = edges.get(id) {
            for &neighbor in neighbors {
                if seen.insert(neighbor) {
                    queue.push_back(neighbor);
                }
            }
        }
    }
    response.complete = gap.is_none();
    if response.complete && request.mode == Mode::Trace {
        gap = decide(&mut response);
    }
    finish(response, gap, selection)
}

// Only a complete trace can reach this step. The ranking has no role here.
fn decide(response: &mut Response) -> Option<QueryGap> {
    let mut questions = response
        .evidence
        .iter()
        .filter(|row| row.event.kind == Kind::Question);
    let Some(question) = questions.next() else {
        return Some(QueryGap::MissingQuestion);
    };
    if questions.next().is_some() {
        return Some(QueryGap::AmbiguousQuestion);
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
        return Some(QueryGap::NoDirectReply);
    }

    // Edges point from a replacement to the answer it retires. Peel off
    // unretired answers to detect cycles even behind a single apparent winner.
    let mut incoming: BTreeMap<_, _> = answers.keys().map(|&id| (id, 0usize)).collect();
    for &target in answers.values().flatten().flatten() {
        let Some(count) = incoming.get_mut(target) else {
            // An explicit replacement needs an eligible answer on both ends.
            return Some(QueryGap::InvalidPrecedence);
        };
        *count += 1;
    }
    let mut ready: Vec<_> = incoming
        .iter()
        .filter_map(|(&id, &count)| (count == 0).then_some(id))
        .collect();
    if ready.len() != 1 {
        response.status = Status::Conflict;
        return None;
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
    None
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

    fn trace_text(text: &str) -> Request {
        Request {
            mode: Mode::Trace,
            anchor: Anchor::Text(text.into()),
            ..trace("q")
        }
    }

    fn make_event(id: &str, kind: Kind, text: &str) -> Event {
        Event {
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
            reply_to: None,
            cites: Vec::new(),
            corrects: None,
            supersedes: None,
            mirror_of: None,
        }
    }

    #[test]
    fn trace_prefers_question_component_over_verbose_note_distractor() {
        let mut answer = row("a", Kind::Reply, "Use satin.");
        answer.event.reply_to = Some("q".into());
        let data = view([
            row(
                "n_top",
                Kind::Note,
                "cobalt rim kiln finish recap from yesterday",
            ),
            row("n_two", Kind::Note, "cobalt rim kiln finish checklist"),
            row("q", Kind::Question, "cobalt rim choice"),
            answer,
        ]);
        let search = evaluate(&data, &search_text("cobalt rim kiln finish"), "g");
        assert_eq!(ids(&search), ["n_top", "n_two", "q"]);

        MATERIALIZED.set(0);
        let traced = evaluate(&data, &trace_text("cobalt rim kiln finish"), "g");
        assert_eq!(traced.status, Status::Supported);
        assert_eq!(traced.current.as_deref(), Some("a"));
        assert!(traced.complete && traced.gap.is_none());
        assert_eq!(ids(&traced), ["q", "a"]);
        assert_eq!(traced.work.reads, 3);
        assert_eq!(MATERIALIZED.get(), traced.evidence.len());
    }

    #[test]
    fn trace_does_not_promote_lower_scoring_answered_question_over_unanswered_topic() {
        let mut low_reply = make_event("a_low", Kind::Reply, "Use cedar.");
        low_reply.reply_to = Some("q_low".into());
        let base = vec![
            Record::Event {
                event: Box::new(make_event("q_low", Kind::Question, "cobalt wood choice")),
            },
            Record::Event {
                event: Box::new(low_reply),
            },
            Record::Witness {
                id: "a_low".into(),
                actor: Actor::Owner,
                delivery: Delivery::Direct,
                seen: 2,
            },
            Record::Event {
                event: Box::new(make_event(
                    "q_high",
                    Kind::Question,
                    "cobalt rim glaze spec",
                )),
            },
        ];

        // Unanswered higher-scoring question fails honestly to no_direct_reply.
        let mut unanswered = Snapshot::default();
        unanswered.apply(&base).unwrap();
        MATERIALIZED.set(0);
        let res = unanswered.query(&trace_text("cobalt rim glaze")).unwrap();
        assert_eq!(res.status, Status::Unknown);
        assert_eq!(res.current, None);
        assert_eq!(res.gap.as_deref(), Some("no_direct_reply"));
        assert_eq!(ids(&res), ["q_high"]);
        assert_eq!(MATERIALIZED.get(), res.evidence.len());

        // Relay-only reply on higher-scoring question still fails honestly.
        let mut relay_records = base.clone();
        let mut relay_reply = make_event("r_high", Kind::Reply, "Relay says gloss.");
        relay_reply.reply_to = Some("q_high".into());
        relay_records.push(Record::Event {
            event: Box::new(relay_reply),
        });
        relay_records.push(Record::Witness {
            id: "r_high".into(),
            actor: Actor::Owner,
            delivery: Delivery::Relay,
            seen: 2,
        });
        let mut relay_only = Snapshot::default();
        relay_only.apply(&relay_records).unwrap();
        MATERIALIZED.set(0);
        let res = relay_only.query(&trace_text("cobalt rim glaze")).unwrap();
        assert_eq!(res.status, Status::Unknown);
        assert_eq!(res.current, None);
        assert_eq!(res.gap.as_deref(), Some("no_direct_reply"));
        assert_eq!(ids(&res), ["q_high", "r_high"]);
        assert_eq!(MATERIALIZED.get(), res.evidence.len());

        // Withdrawn supersession blocks the higher-scoring question component.
        let mut withdrawn_records = base;
        let mut first = make_event("a_high", Kind::Reply, "Matte");
        first.reply_to = Some("q_high".into());
        let mut second = make_event("b_high", Kind::Reply, "Gloss");
        second.reply_to = Some("q_high".into());
        second.supersedes = Some("a_high".into());
        withdrawn_records.extend([
            Record::Event {
                event: Box::new(first),
            },
            Record::Witness {
                id: "a_high".into(),
                actor: Actor::Owner,
                delivery: Delivery::Direct,
                seen: 2,
            },
            Record::Event {
                event: Box::new(second),
            },
            Record::Witness {
                id: "b_high".into(),
                actor: Actor::Owner,
                delivery: Delivery::Direct,
                seen: 3,
            },
            Record::Withdraw {
                id: "b_high".into(),
            },
        ]);
        let mut withdrawn = Snapshot::default();
        withdrawn.apply(&withdrawn_records).unwrap();
        MATERIALIZED.set(0);
        let res = withdrawn.query(&trace_text("cobalt rim glaze")).unwrap();
        assert_eq!(res.status, Status::Unknown);
        assert_eq!(res.current, None);
        assert!(!res.complete);
        assert_eq!(res.gap.as_deref(), Some("missing_evidence"));
        assert_eq!(ids(&res), ["q_high", "a_high"]);
        assert_eq!(MATERIALIZED.get(), res.evidence.len());
    }

    #[test]
    fn trace_fails_closed_on_tied_question_components_without_materializing() {
        let mut a1 = row("a1", Kind::Reply, "Use matte.");
        a1.event.reply_to = Some("q1".into());
        let tied = view([
            row("q1", Kind::Question, "cobalt rim bowl"),
            a1,
            row("q2", Kind::Question, "cobalt rim plate"),
        ]);
        MATERIALIZED.set(0);
        let result = evaluate(&tied, &trace_text("cobalt rim"), "g");
        assert_eq!(result.status, Status::Unknown);
        assert_eq!(result.current, None);
        assert!(!result.complete);
        assert_eq!(result.gap.as_deref(), Some("ambiguous_match"));
        assert!(result.evidence.is_empty());
        assert_eq!((result.work.reads, result.work.evidence_bytes), (1, 2));
        assert_eq!(MATERIALIZED.get(), 0);

        // A tie at a lower score does not hide a unique higher-scoring winner.
        let mut a_win = row("a_win", Kind::Reply, "Use satin.");
        a_win.event.reply_to = Some("q_win".into());
        let with_winner = view([
            row("q1", Kind::Question, "cobalt bowl"),
            row("q2", Kind::Question, "cobalt plate"),
            row("q_win", Kind::Question, "cobalt rim glaze"),
            a_win,
        ]);
        MATERIALIZED.set(0);
        let won = evaluate(&with_winner, &trace_text("cobalt rim glaze"), "g");
        assert_eq!(won.status, Status::Supported);
        assert_eq!(won.current.as_deref(), Some("a_win"));
        assert_eq!(MATERIALIZED.get(), won.evidence.len());

        // When no question component matches, fall back to the first ranked hit.
        let notes_only = view([
            row("n1", Kind::Note, "cobalt rim"),
            row("n2", Kind::Note, "cobalt rim"),
        ]);
        MATERIALIZED.set(0);
        let fallback = evaluate(&notes_only, &trace_text("cobalt rim"), "g");
        assert_eq!(fallback.status, Status::Unknown);
        assert_eq!(fallback.gap.as_deref(), Some("missing_question"));
        assert_eq!(ids(&fallback), ["n1"]);
        assert_eq!(MATERIALIZED.get(), 1);
    }

    #[test]
    fn trace_combines_split_terms_across_question_and_reply() {
        let mut a_target = row("a_target", Kind::Reply, "Use satin glaze");
        a_target.event.reply_to = Some("q_target".into());
        let mut a_other = row("a_other", Kind::Reply, "Keep raw clay");
        a_other.event.reply_to = Some("q_other".into());
        let data = view([
            row("n_all", Kind::Note, "cobalt rim satin glaze notes"),
            row("q_other", Kind::Question, "cobalt rim cup"),
            a_other,
            row("q_target", Kind::Question, "cobalt choice"),
            a_target,
        ]);
        MATERIALIZED.set(0);
        let result = evaluate(&data, &trace_text("cobalt rim satin glaze"), "g");
        assert_eq!(result.status, Status::Supported);
        assert_eq!(result.current.as_deref(), Some("a_target"));
        assert_eq!(ids(&result), ["a_target", "q_target"]);
        assert_eq!(MATERIALIZED.get(), result.evidence.len());

        // Equal component union score breaks ties by best single-event score.
        let mut split_reply = row("a_split", Kind::Reply, "rim choice");
        split_reply.event.reply_to = Some("q_split".into());
        let mut concentrated_reply = row("a_full", Kind::Reply, "Use matte");
        concentrated_reply.event.reply_to = Some("q_full".into());
        let tie_break = view([
            row("q_split", Kind::Question, "cobalt"),
            split_reply,
            row("q_full", Kind::Question, "cobalt rim"),
            concentrated_reply,
        ]);
        MATERIALIZED.set(0);
        let won = evaluate(&tie_break, &trace_text("cobalt rim"), "g");
        assert_eq!(won.status, Status::Supported);
        assert_eq!(won.current.as_deref(), Some("a_full"));
        assert_eq!(ids(&won), ["q_full", "a_full"]);
        assert_eq!(MATERIALIZED.get(), won.evidence.len());
    }

    #[test]
    fn trace_recovers_deterministically_on_large_non_isomorphic_graph_within_budgets() {
        let mut records = Vec::new();
        // 40 multi-node distractor note/quote/review/commit/merge components (200 events).
        for i in 0..40usize {
            let root = format!("d{i:02}_n0");
            records.push(Record::Event {
                event: Box::new(make_event(
                    &root,
                    Kind::Note,
                    &format!("amber kiln glaze finish archive entry {i}"),
                )),
            });
            let kind_seq = [Kind::Quote, Kind::Commit, Kind::Review, Kind::Merge];
            for (step, kind) in kind_seq.into_iter().enumerate() {
                let id = format!("d{i:02}_k{}", step + 1);
                let mut ev = make_event(
                    &id,
                    kind,
                    &format!("amber kiln glaze finish detail {i} {step}"),
                );
                if i.is_multiple_of(2) {
                    ev.cites = vec![root.clone()];
                } else {
                    ev.cites = vec![if step == 0 {
                        root.clone()
                    } else {
                        format!("d{i:02}_k{step}")
                    }];
                }
                records.push(Record::Event {
                    event: Box::new(ev),
                });
            }
        }

        // 40 unrelated question components of varied shapes (120 events), matching <= 2 terms.
        for i in 0..40usize {
            let qid = format!("u{i:02}_q");
            let qtext = match i % 3 {
                0 => format!("amber vessel {i}"),
                1 => format!("amber kiln tray {i}"),
                _ => format!("cedar stand {i}"),
            };
            records.push(Record::Event {
                event: Box::new(make_event(&qid, Kind::Question, &qtext)),
            });
            let aid = format!("u{i:02}_a");
            let mut reply = make_event(&aid, Kind::Reply, &format!("standard batch {i}"));
            reply.reply_to = Some(qid.clone());
            records.push(Record::Event {
                event: Box::new(reply),
            });
            if i.is_multiple_of(2) {
                records.push(Record::Witness {
                    id: aid.clone(),
                    actor: Actor::Owner,
                    delivery: Delivery::Direct,
                    seen: 2,
                });
            }
            let cid = format!("u{i:02}_c");
            let mut note = make_event(&cid, Kind::Note, &format!("shelf log {i}"));
            note.cites = vec![aid];
            records.push(Record::Event {
                event: Box::new(note),
            });
        }

        // Target component: terms split across question + replies + citing note (4 distinct terms).
        let q_win = make_event("target_q", Kind::Question, "amber glaze choice");
        let mut a_old = make_event("target_a1", Kind::Reply, "kiln matte");
        a_old.reply_to = Some("target_q".into());
        let mut a_cur = make_event("target_a2", Kind::Reply, "finish satin");
        a_cur.reply_to = Some("target_q".into());
        a_cur.supersedes = Some("target_a1".into());
        a_cur.effective = 2;
        a_cur.seen = 3;
        let mut a_cur_mirror = a_cur.clone();
        a_cur_mirror.id = "target_a2_copy".into();
        a_cur_mirror.native = "target_a2_copy".into();
        a_cur_mirror.mirror_of = Some("target_a2".into());
        let mut linked_note = make_event("target_note", Kind::Note, "sample tile ready");
        linked_note.cites = vec!["target_a2_copy".into()];

        records.extend([
            Record::Event {
                event: Box::new(q_win),
            },
            Record::Event {
                event: Box::new(a_old),
            },
            Record::Witness {
                id: "target_a1".into(),
                actor: Actor::Owner,
                delivery: Delivery::Direct,
                seen: 2,
            },
            Record::Event {
                event: Box::new(a_cur),
            },
            Record::Witness {
                id: "target_a2".into(),
                actor: Actor::Owner,
                delivery: Delivery::Direct,
                seen: 3,
            },
            Record::Event {
                event: Box::new(a_cur_mirror),
            },
            Record::Event {
                event: Box::new(linked_note),
            },
        ]);

        let mut forward = Snapshot::default();
        forward.apply(&records).unwrap();
        records.reverse();
        let mut backward = Snapshot::default();
        backward.apply(&records).unwrap();
        assert_eq!(forward.generation(), backward.generation());

        let mut request = trace_text("amber kiln glaze finish");
        request.max_reads = 16;
        request.max_bytes = 16_384;
        MATERIALIZED.set(0);
        let full = forward.query(&request).unwrap();
        assert!(full.work.scanned >= 325);
        assert_eq!(full.status, Status::Supported);
        assert_eq!(full.current.as_deref(), Some("target_a2"));
        assert!(full.complete && full.gap.is_none());
        assert_eq!(
            ids(&full),
            ["target_q", "target_a1", "target_a2", "target_note"]
        );
        assert_eq!(MATERIALIZED.get(), full.evidence.len());
        assert_eq!(backward.query(&request).unwrap(), full);

        // Exact read and byte budgets never produce Supported and never materialize uncharged rows.
        let full_bytes = serde_json::to_vec(&full.evidence).unwrap().len();
        assert_eq!(full.work.evidence_bytes, full_bytes);
        for (max_reads, max_bytes, expected_gap, expected_reads, expected_mat, expected_len) in [
            (1, full_bytes, "read_limit", 1, 0, 0),
            (3, full_bytes, "read_limit", 3, 2, 2),
            (16, 2, "byte_limit", 2, 1, 0),
            (16, full_bytes - 1, "byte_limit", 5, 4, 3),
        ] {
            let cut_req = Request {
                max_reads,
                max_bytes,
                ..request.clone()
            };
            MATERIALIZED.set(0);
            let cut = forward.query(&cut_req).unwrap();
            assert_eq!(cut.status, Status::Unknown);
            assert_eq!(cut.current, None);
            assert!(!cut.complete);
            assert_eq!(cut.gap.as_deref(), Some(expected_gap));
            assert_eq!(cut.work.reads, expected_reads);
            assert_eq!(MATERIALIZED.get(), expected_mat);
            assert_eq!(cut.evidence.len(), expected_len);
            assert_eq!(
                cut.work.evidence_bytes,
                serde_json::to_vec(&cut.evidence).unwrap().len()
            );
        }

        // Adding a second question component with identical (4, 2) rank triggers ambiguous_match.
        let mut tied_extra = vec![Record::Event {
            event: Box::new(make_event("tie_q", Kind::Question, "amber glaze twin")),
        }];
        let mut tie_r1 = make_event("tie_r1", Kind::Reply, "kiln finish twin");
        tie_r1.reply_to = Some("tie_q".into());
        tied_extra.push(Record::Event {
            event: Box::new(tie_r1),
        });
        forward.apply(&tied_extra).unwrap();
        MATERIALIZED.set(0);
        let amb = forward.query(&request).unwrap();
        assert_eq!(amb.status, Status::Unknown);
        assert_eq!(amb.current, None);
        assert!(!amb.complete);
        assert_eq!(amb.gap.as_deref(), Some("ambiguous_match"));
        assert!(amb.evidence.is_empty());
        assert_eq!((amb.work.reads, amb.work.evidence_bytes), (1, 2));
        assert_eq!(MATERIALIZED.get(), 0);
    }

    #[test]
    fn trace_discovers_unhit_question_via_linked_reply_and_note() {
        let mut reply = row("a", Kind::Reply, "Use cobalt glaze");
        reply.event.reply_to = Some("q".into());
        let mut linked_note = row("c", Kind::Note, "Confirmed satin look");
        linked_note.event.cites = vec!["a".into()];
        let data = view([
            row("n_distractor", Kind::Note, "cobalt satin catalog notes"),
            row("q", Kind::Question, "Which finish?"),
            reply,
            linked_note,
        ]);
        MATERIALIZED.set(0);
        let result = evaluate(&data, &trace_text("cobalt satin"), "g");
        assert_eq!(result.status, Status::Supported);
        assert_eq!(result.current.as_deref(), Some("a"));
        assert!(result.complete && result.gap.is_none());
        assert_eq!(ids(&result), ["a", "c", "q"]);
        assert_eq!(MATERIALIZED.get(), result.evidence.len());

        // Single-hop: unhit question reached purely via a linked note citing the question.
        let mut direct = row("a", Kind::Reply, "Matte");
        direct.event.reply_to = Some("q".into());
        let mut citing = row("c", Kind::Note, "cobalt satin reference");
        citing.event.cites = vec!["q".into()];
        let note_linked = view([
            row("n_distractor", Kind::Note, "cobalt satin catalog notes"),
            row("q", Kind::Question, "Which finish?"),
            direct,
            citing,
        ]);
        MATERIALIZED.set(0);
        let via_note = evaluate(&note_linked, &trace_text("cobalt satin"), "g");
        assert_eq!(via_note.status, Status::Supported);
        assert_eq!(via_note.current.as_deref(), Some("a"));
        assert_eq!(ids(&via_note), ["c", "q", "a"]);
        assert_eq!(MATERIALIZED.get(), via_note.evidence.len());
    }

    #[test]
    fn trace_breaks_intra_component_seed_ties_by_ascending_id() {
        let mut a_reply = row("a_r", Kind::Reply, "cobalt rim matte");
        a_reply.event.reply_to = Some("z_q".into());
        let mut mid_note = row("m_n", Kind::Note, "cobalt rim check");
        mid_note.event.cites = vec!["z_q".into()];
        let data = view([
            row("z_q", Kind::Question, "cobalt rim choice"),
            a_reply,
            mid_note,
        ]);
        MATERIALIZED.set(0);
        let full = evaluate(&data, &trace_text("cobalt rim"), "g");
        assert_eq!(full.status, Status::Supported);
        assert_eq!(full.current.as_deref(), Some("a_r"));
        assert_eq!(ids(&full), ["a_r", "z_q", "m_n"]);
        assert_eq!(MATERIALIZED.get(), full.evidence.len());

        let mut single = trace_text("cobalt rim");
        single.max_reads = 2;
        MATERIALIZED.set(0);
        let first = evaluate(&data, &single, "g");
        assert_eq!(first.gap.as_deref(), Some("read_limit"));
        assert_eq!(ids(&first), ["a_r"]);
        assert_eq!(MATERIALIZED.get(), 1);

        let mut z_reply = row("z_r", Kind::Reply, "cobalt rim matte");
        z_reply.event.reply_to = Some("a_q".into());
        let flipped = view([row("a_q", Kind::Question, "cobalt rim choice"), z_reply]);
        MATERIALIZED.set(0);
        let flipped_first = evaluate(&flipped, &single, "g");
        assert_eq!(flipped_first.gap.as_deref(), Some("read_limit"));
        assert_eq!(ids(&flipped_first), ["a_q"]);
        assert_eq!(MATERIALIZED.get(), 1);
    }
}
