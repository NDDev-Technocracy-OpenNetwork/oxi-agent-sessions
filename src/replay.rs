use super::*;

type Events<'a> = BTreeMap<&'a str, &'a Event>;
type Links<'a> = BTreeMap<&'a str, Vec<&'a str>>;

pub(super) fn identifier(value: &str) -> bool {
    (1..=96).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'_' | b'-'))
}

impl Event {
    fn validate(&self) -> Result<(), Error> {
        if self.text.len() > MAX_TEXT {
            return Err(Error::Limit);
        }
        if self.revision == 0
            || self.text.trim().is_empty()
            || self.cites.len() > 16
            || (self.scope != "*" && !identifier(&self.scope))
            || ![
                &self.id,
                &self.source,
                &self.native,
                &self.project,
                &self.role,
            ]
            .into_iter()
            .chain(&self.cites)
            .chain(&self.reply_to)
            .chain(&self.corrects)
            .chain(&self.supersedes)
            .chain(&self.mirror_of)
            .all(|value| identifier(value))
        {
            return Err(Error::InvalidRecord);
        }
        Ok(())
    }

    // A copy has its own occurrence identity, observation time and witness.
    fn copies(&self, other: &Self) -> bool {
        self.project == other.project
            && self.scope == other.scope
            && self.kind == other.kind
            && self.role == other.role
            && self.effective == other.effective
            && self.text == other.text
            && self.reply_to == other.reply_to
            && self.cites == other.cites
            && self.corrects == other.corrects
            && self.supersedes == other.supersedes
    }

    fn applies_to(&self, request: &Request) -> bool {
        self.project == request.project && (self.scope == "*" || self.scope == request.scope)
    }
}

// Walk outward from originals. A chain with an absent parent stops at its
// first available copy, whose missing link will mark it incomplete.
fn representatives<'a>(events: &Events<'a>) -> BTreeMap<&'a str, &'a str> {
    let mut copies = Links::new();
    let mut pending = Vec::new();
    for (&id, event) in events {
        match event.mirror_of.as_deref() {
            Some(parent) if events.contains_key(parent) => {
                copies.entry(parent).or_default().push(id)
            }
            _ => pending.push((id, id)),
        }
    }
    let mut roots = BTreeMap::new();
    while let Some((id, root)) = pending.pop() {
        roots.insert(id, root);
        if let Some(children) = copies.get(id) {
            pending.extend(children.iter().map(|&child| (child, root)));
        }
    }
    roots
}

impl Snapshot {
    /// Apply one unordered batch. Errors leave the entire snapshot unchanged.
    pub fn apply(&mut self, batch: &[Record]) -> Result<(), Error> {
        if batch.len() > MAX_RECORDS {
            return Err(Error::Limit);
        }
        // Borrow payloads until all collisions, including those with earlier
        // batches, have been checked. Copy only newly accepted events.
        let mut events: Events<'_> = self.events.values().map(|e| (e.id.as_str(), e)).collect();
        let mut witnesses = self.witnesses.clone();
        let mut withdrawn = self.withdrawn.clone();
        for record in batch {
            match record {
                Record::Event { event } => {
                    let event = event.as_ref();
                    event.validate()?;
                    if events
                        .insert(&event.id, event)
                        .is_some_and(|old| old != event)
                    {
                        return Err(Error::Collision);
                    }
                }
                Record::Witness {
                    id,
                    actor,
                    delivery,
                    seen,
                } if identifier(id) => {
                    let witness = (*actor, *delivery, *seen);
                    if witnesses
                        .insert(id.clone(), witness)
                        .is_some_and(|old| old != witness)
                    {
                        return Err(Error::Collision);
                    }
                }
                Record::Withdraw { id } if identifier(id) => {
                    withdrawn.insert(id.clone());
                }
                _ => return Err(Error::InvalidRecord),
            }
        }
        let count = events.len() + witnesses.len() + withdrawn.len();
        if count > MAX_RECORDS {
            return Err(Error::Limit);
        }
        // The maps only grow, and every existing value was checked for equality.
        if count == self.events.len() + self.witnesses.len() + self.withdrawn.len() {
            return Ok(());
        }

        // Ordered metadata followed by one compact JSON object per occurrence.
        // Check the byte bound incrementally, even across partitioned replays.
        let mut state =
            serde_json::to_vec(&(&witnesses, &withdrawn)).map_err(|_| Error::InvalidRecord)?;
        let mut triples = BTreeSet::new();
        for event in events.values() {
            if !triples.insert((&event.source, &event.native, event.revision)) {
                return Err(Error::Collision);
            }
            if let Some(parent) = event.mirror_of.as_deref().and_then(|id| events.get(id))
                && !event.copies(parent)
            {
                return Err(Error::InvalidRecord);
            }
            state.push(b'\n');
            serde_json::to_writer(&mut state, event).map_err(|_| Error::InvalidRecord)?;
            if state.len() > MAX_INPUT {
                return Err(Error::Limit);
            }
        }
        // Cyclic mirrors have no original, even when all their fields agree.
        if representatives(&events).len() != events.len() {
            return Err(Error::InvalidRecord);
        }

        for record in batch {
            if let Record::Event { event } = record {
                self.events
                    .entry(event.id.clone())
                    .or_insert_with(|| event.as_ref().clone());
            }
        }
        self.witnesses = witnesses;
        self.withdrawn = withdrawn;
        self.generation = digest(&state);
        Ok(())
    }

    pub(super) fn view(&self, request: &Request) -> View<'_> {
        let (hidden, predecessors) = self.suppression(request);
        let visible: Events<'_> = self
            .events
            .values()
            .filter(|e| {
                e.applies_to(request)
                    && e.effective <= request.valid_at
                    && e.seen <= request.known_at
                    && !hidden.contains(e.id.as_str())
            })
            .map(|e| (e.id.as_str(), e))
            .collect();
        let roots = representatives(&visible);
        let mut rows = BTreeMap::new();
        let mut blocked = BTreeSet::new();
        for (id, original) in visible {
            let mut event = Cow::Borrowed(original);
            let rewrite = original
                .reply_to
                .iter()
                .chain(&original.corrects)
                .chain(&original.supersedes)
                .chain(&original.mirror_of)
                .chain(&original.cites)
                .any(|id| roots.get(id.as_str()).copied() != Some(id.as_str()));
            let complete = !rewrite || remap(event.to_mut(), &roots);
            if !complete || predecessors.contains(id) {
                blocked.insert(id.to_owned());
            }
            let (actor, delivery, witnessed_at) = match self.witnesses.get(id) {
                Some(&(actor, delivery, tick)) if tick <= request.known_at => {
                    (actor, delivery, Some(tick))
                }
                _ => (Actor::Unknown, Delivery::Unknown, None),
            };
            rows.insert(
                id.to_owned(),
                Visible {
                    event,
                    actor,
                    delivery,
                    witnessed_at,
                },
            );
        }
        View { rows, blocked }
    }

    // Access is current even for historical reads. Revisions share withdrawal
    // but only explicit correction and supersession links lead to predecessors.
    fn suppression(&self, request: &Request) -> (BTreeSet<&str>, BTreeSet<&str>) {
        if self.withdrawn.is_empty() {
            return Default::default();
        }
        let mut families = Links::new();
        let mut prior = Links::new();
        let mut revisions = BTreeMap::new();
        for event in self.events.values() {
            let id = event.id.as_str();
            if let Some(sibling) = revisions.insert((&event.source, &event.native), id) {
                connect(&mut families, id, sibling);
            }
            if let Some(parent) = event.mirror_of.as_deref() {
                connect(&mut families, id, parent);
                connect(&mut prior, id, parent);
            }
            if event.applies_to(request) {
                let targets = prior.entry(id).or_default();
                targets.extend(event.corrects.as_deref());
                targets.extend(event.supersedes.as_deref());
            }
        }
        let hidden = reachable(&families, self.withdrawn.iter().map(String::as_str));
        let predecessors = reachable(&prior, hidden.iter().copied());
        (hidden, predecessors)
    }
}

fn connect<'a>(graph: &mut Links<'a>, a: &'a str, b: &'a str) {
    graph.entry(a).or_default().push(b);
    graph.entry(b).or_default().push(a);
}

fn reachable<'a>(graph: &Links<'a>, seeds: impl Iterator<Item = &'a str>) -> BTreeSet<&'a str> {
    let mut pending: Vec<_> = seeds.collect();
    let mut reached = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if reached.insert(id)
            && let Some(next) = graph.get(id)
        {
            pending.extend(next.iter().copied());
        }
    }
    reached
}

fn remap(event: &mut Event, roots: &BTreeMap<&str, &str>) -> bool {
    let mut complete = true;
    let mut resolve = |id: &mut String| {
        let Some(&root) = roots.get(id.as_str()) else {
            complete = false;
            return false;
        };
        if id.as_str() != root {
            root.clone_into(id);
        }
        true
    };
    for edge in [
        &mut event.reply_to,
        &mut event.corrects,
        &mut event.supersedes,
        &mut event.mirror_of,
    ] {
        if edge.as_mut().is_some_and(|id| !resolve(id)) {
            *edge = None;
        }
    }
    event.cites.retain_mut(resolve);
    complete
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: &str) -> Event {
        Event {
            id: id.into(),
            source: "desk".into(),
            native: id.into(),
            revision: 1,
            project: "glaze".into(),
            scope: "*".into(),
            kind: Kind::Note,
            role: "user".into(),
            effective: 1,
            seen: 2,
            text: "Fire at 900°C.".into(),
            reply_to: None,
            cites: vec![],
            corrects: None,
            supersedes: None,
            mirror_of: None,
        }
    }

    fn row(event: Event) -> Record {
        Record::Event {
            event: Box::new(event),
        }
    }

    fn witness(seen: u64) -> Record {
        Record::Witness {
            id: "a".into(),
            actor: Actor::Owner,
            delivery: Delivery::Direct,
            seen,
        }
    }

    fn request() -> Request {
        Request {
            mode: Mode::Trace,
            anchor: Anchor::Id("a".into()),
            project: "glaze".into(),
            scope: "kiln".into(),
            valid_at: 1,
            known_at: 2,
            max_reads: 6,
            max_bytes: 8192,
            expected_generation: None,
        }
    }

    #[test]
    fn generation_covers_unseen_metadata_and_ignores_replay_order() {
        let a = row(note("a"));
        let cut = Record::Withdraw { id: "b".into() };
        let mut split = Snapshot::default();
        split.apply(std::slice::from_ref(&a)).unwrap();
        let first = split.generation().to_owned();
        split.apply(&[witness(3)]).unwrap();
        assert_ne!(split.generation(), first);
        let second = split.generation().to_owned();
        split.apply(std::slice::from_ref(&cut)).unwrap();
        assert_ne!(split.generation(), second);

        let mut replay = Snapshot::default();
        replay
            .apply(&[cut.clone(), witness(3), a.clone(), cut, a, witness(3)])
            .unwrap();
        assert_eq!(replay.generation(), split.generation());
        assert_eq!(replay.generation().len(), 64);
        let early = replay.view(&request());
        let citation = early.rows["a"].materialize();
        assert_eq!(
            (citation.actor, citation.delivery, citation.witnessed_at),
            (Actor::Unknown, Delivery::Unknown, None)
        );
        assert_eq!((citation.start, citation.end), (0, "Fire at 900°C.".len()));
        assert_eq!(citation.sha256, digest("Fire at 900°C.".as_bytes()));
        let later = replay.view(&Request {
            known_at: 3,
            ..request()
        });
        let citation = &later.rows["a"];
        assert_eq!(
            (citation.actor, citation.delivery, citation.witnessed_at),
            (Actor::Owner, Delivery::Direct, Some(3))
        );
    }

    #[test]
    fn a_failed_batch_publishes_neither_new_rows_nor_withdrawals() {
        let mut snapshot = Snapshot::default();
        snapshot.apply(&[row(note("a")), witness(2)]).unwrap();
        let before = snapshot.generation().to_owned();
        let changed = Event {
            seen: 3,
            ..note("a")
        };
        let reused = Event {
            native: "a".into(),
            ..note("other")
        };
        for collision in [row(changed), row(reused), witness(3)] {
            let batch = [
                row(note("new")),
                Record::Withdraw { id: "a".into() },
                collision,
            ];
            assert_eq!(snapshot.apply(&batch), Err(Error::Collision));
            assert_eq!(snapshot.generation(), before);
            let view = snapshot.view(&request());
            assert_eq!(view.rows.len(), 1);
            assert_eq!(view.rows["a"].witnessed_at, Some(2));
        }
    }

    #[test]
    fn only_visible_targets_survive_and_mirror_ids_resolve_to_the_original() {
        let original = note("z");
        let copy = Event {
            mirror_of: Some("z".into()),
            ..note("m")
        };
        let leaf = Event {
            mirror_of: Some("m".into()),
            ..note("l")
        };
        let linked = Event {
            reply_to: Some("l".into()),
            corrects: Some("future".into()),
            supersedes: Some("late".into()),
            cites: ["m", "other", "store", "absent"].map(String::from).into(),
            ..note("a")
        };
        let mut snapshot = Snapshot::default();
        snapshot
            .apply(&[
                row(linked),
                row(leaf),
                row(copy),
                row(original),
                row(Event {
                    effective: 2,
                    ..note("future")
                }),
                row(Event {
                    seen: 3,
                    ..note("late")
                }),
                row(Event {
                    project: "other".into(),
                    ..note("other")
                }),
                row(Event {
                    scope: "store".into(),
                    ..note("store")
                }),
            ])
            .unwrap();

        let view = snapshot.view(&request());
        assert_eq!(view.rows.len(), 4);
        assert_eq!(view.rows["l"].event.mirror_of.as_deref(), Some("z"));
        let event = &view.rows["a"].event;
        assert_eq!(event.reply_to.as_deref(), Some("z"));
        assert_eq!(event.cites, ["z"]);
        assert_eq!(event.corrects, None);
        assert_eq!(event.supersedes, None);
        assert_eq!(view.blocked, BTreeSet::from(["a".into()]));
    }

    #[test]
    fn missing_mirror_is_redacted_and_late_targets_are_verified_atomically() {
        let copy = Event {
            mirror_of: Some("z".into()),
            ..note("m")
        };
        let mut snapshot = Snapshot::default();
        snapshot.apply(&[row(copy)]).unwrap();
        let incomplete = snapshot.view(&request());
        assert_eq!(incomplete.rows["m"].event.mirror_of, None);
        assert!(incomplete.blocked.contains("m"));
        let before = snapshot.generation().to_owned();
        for invalid in [
            Event {
                text: "Different".into(),
                ..note("z")
            },
            Event {
                reply_to: Some("q".into()),
                ..note("z")
            },
            Event {
                scope: "kiln".into(),
                ..note("z")
            },
            Event {
                mirror_of: Some("m".into()),
                ..note("z")
            },
        ] {
            assert_eq!(snapshot.apply(&[row(invalid)]), Err(Error::InvalidRecord));
            assert_eq!(snapshot.generation(), before);
        }
        snapshot.apply(&[row(note("z"))]).unwrap();
        assert!(snapshot.view(&request()).blocked.is_empty());
    }

    #[test]
    fn withdrawal_follows_revisions_and_mirrors_but_respects_scope_for_predecessors() {
        let mut snapshot = Snapshot::default();
        snapshot
            .apply(&[Record::Withdraw { id: "copy".into() }])
            .unwrap();
        let later = Event {
            scope: "kiln".into(),
            effective: 4,
            seen: 5,
            supersedes: Some("a".into()),
            ..note("b")
        };
        let replacement = Event {
            scope: "kiln".into(),
            effective: 6,
            seen: 7,
            corrects: Some("b".into()),
            ..note("c")
        };
        let revision = Event {
            revision: 2,
            native: "c".into(),
            ..note("revised")
        };
        let copy = Event {
            mirror_of: Some("revised".into()),
            ..note("copy")
        };
        let neighbor = Event {
            source: "shelf".into(),
            native: "c".into(),
            ..note("neighbor")
        };
        let reference = Event {
            cites: vec!["revised".into()],
            ..note("ref")
        };
        let batch = [
            copy,
            revision,
            replacement,
            later,
            note("a"),
            neighbor,
            reference,
        ]
        .map(row);
        snapshot.apply(&batch).unwrap();
        snapshot.apply(&batch).unwrap();

        let early = snapshot.view(&request());
        assert!(early.blocked.contains("a"));
        assert!(early.rows.contains_key("neighbor"));
        assert!(early.blocked.contains("ref"));
        assert!(early.rows["ref"].event.cites.is_empty());
        let store = snapshot.view(&Request {
            scope: "store".into(),
            ..request()
        });
        assert!(!store.blocked.contains("a"));
        let now = snapshot.view(&Request {
            valid_at: 9,
            known_at: 9,
            ..request()
        });
        assert!(now.blocked.contains("b"));
        for id in ["c", "revised", "copy"] {
            assert!(!now.rows.contains_key(id));
        }
    }

    #[test]
    fn replay_limits_hold_across_batches() {
        let mut snapshot = Snapshot::default();
        let mut batch: Vec<_> = (0..=MAX_RECORDS)
            .map(|n| Record::Withdraw { id: n.to_string() })
            .collect();
        assert_eq!(snapshot.apply(&batch), Err(Error::Limit));
        let extra = batch.pop().unwrap();
        snapshot.apply(&batch).unwrap();
        snapshot.apply(&batch).unwrap();
        assert_eq!(snapshot.apply(&[extra]), Err(Error::Limit));
        assert_eq!(snapshot.withdrawn.len(), MAX_RECORDS);

        let mut snapshot = Snapshot::default();
        let rows: Vec<_> = (0..MAX_INPUT / MAX_TEXT)
            .map(|n| {
                row(Event {
                    text: "x".repeat(MAX_TEXT),
                    ..note(&n.to_string())
                })
            })
            .collect();
        let (first, second) = rows.split_at(rows.len() / 2);
        snapshot.apply(first).unwrap();
        let before = snapshot.generation().to_owned();
        assert_eq!(snapshot.apply(second), Err(Error::Limit));
        assert_eq!(snapshot.generation(), before);
    }

    #[test]
    fn malformed_records_are_rejected_before_publication() {
        let mut snapshot = Snapshot::default();
        for invalid in [
            Event {
                revision: 0,
                ..note("a")
            },
            Event {
                text: "  ".into(),
                ..note("a")
            },
            Event {
                source: "*".into(),
                ..note("a")
            },
            Event {
                cites: vec!["b".into(); 17],
                ..note("a")
            },
            Event {
                corrects: Some("a/b".into()),
                ..note("a")
            },
            note(&"x".repeat(97)),
        ] {
            assert_eq!(snapshot.apply(&[row(invalid)]), Err(Error::InvalidRecord));
        }
        let huge = Event {
            text: "x".repeat(MAX_TEXT + 1),
            ..note("a")
        };
        assert_eq!(snapshot.apply(&[row(huge)]), Err(Error::Limit));
        assert!(snapshot.events.is_empty());
    }
}
