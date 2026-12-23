//! The coordination state a revive or replace carries across its own
//! journals: the debt a ready journal leaves, the form of each bounded
//! round, and whether a replace severs at all.
//!
//! Everything here is a pure decision or a small durable file, because
//! the interesting failures are all about which round repeats in which
//! form and which recheck settles a debt. Keeping those decisions out
//! of the launch machinery means a test can prove them without a
//! terminal, and the machinery in `revive.rs` only has to obey them.

use super::super::*;

/// Schema of one revive debt marker.
const DEBT_SCHEMA: &str = "agentctl-revive-debt/v1";

/// The markers' own directory, beside `.revives` rather than inside it:
/// the journal scan refuses an entry it can't judge, and a debt isn't a
/// journal.
const DEBTS_DIRECTORY: &str = ".revive-debts";

/// What a published revive still owes the tree.
///
/// A ready journal pins its candidate by digest, so nothing may rejudge
/// the candidate's carried edge before publication. The debt is the
/// last step before the journal unlinks, and it carries the archive's
/// identity and the old generation's whole token set itself, since the
/// shortcut runs only once the journal is gone and can't read them
/// there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct ReviveDebt {
    schema: String,
    /// The name the journal reserved. A renamed lane's debt is found by
    /// published token and amends under its current name, so this is
    /// provenance rather than the lookup key.
    pub(super) name: String,
    /// The journal that owed this, named so a finding can cite it.
    pub(super) journal: String,
    /// The token `finish_revive` published.
    pub(super) published_token: String,
    /// The archived generation's identity: its token, which is also the
    /// archive directory's suffix.
    pub(super) archive_identity: String,
    /// The old generation's token set, current first, then its former
    /// tokens in recorded order.
    pub(super) old_tokens: Vec<String>,
    pub(super) owed_at: f64,
    #[serde(flatten)]
    unknown: crate::forward_compat::KeptKeys,
}

impl ReviveDebt {
    pub(super) fn new(
        name: &str,
        journal: &str,
        published_token: &str,
        old: &AgentRecord,
        owed_at: f64,
    ) -> Self {
        let mut old_tokens = vec![old.token.clone()];
        for token in old.former_tokens() {
            if !old_tokens.contains(&token) {
                old_tokens.push(token);
            }
        }
        Self {
            schema: DEBT_SCHEMA.to_owned(),
            name: name.to_owned(),
            journal: journal.to_owned(),
            published_token: published_token.to_owned(),
            archive_identity: old.token.clone(),
            old_tokens,
            owed_at,
            unknown: Default::default(),
        }
    }

    /// Whether two debts are the same debt: every identity field,
    /// and not `owed_at`.
    ///
    /// The timestamp is when a run happened to write the marker, so
    /// the rerun after a crash between the debt write and the
    /// journal unlink builds a debt differing in exactly that field
    /// and nothing else. Comparing the whole document made that
    /// rerun refuse itself — "a different revive debt already
    /// stands" — and the journal then never unlinked. Keys a newer
    /// build added aren't identity either, since this build can't
    /// judge what they mean.
    pub(super) fn same_debt(&self, other: &Self) -> bool {
        self.schema == other.schema
            && self.name == other.name
            && self.journal == other.journal
            && self.published_token == other.published_token
            && self.archive_identity == other.archive_identity
            && self.old_tokens == other.old_tokens
    }

    pub(super) fn document(&self) -> Value {
        json!({
            "name": self.name,
            "journal": self.journal,
            "published_token": self.published_token,
            "archive_identity": self.archive_identity,
            "old_tokens": self.old_tokens,
            "owed_at": self.owed_at,
        })
    }
}

fn debts_directory(registry: &Path) -> PathBuf {
    registry.join(DEBTS_DIRECTORY)
}

fn debt_path(registry: &Path, published_token: &str) -> Result<PathBuf> {
    if !super::token(published_token) {
        return Err(fail("invalid revive debt token"));
    }
    Ok(debts_directory(registry).join(format!("{published_token}.json")))
}

/// Write one debt atomically and synced. Rewriting the same debt is the
/// crash repeat, so a marker standing with the same identity is
/// success whatever time each run stamped on it, and the standing
/// marker keeps its own timestamp; a different debt for the same
/// published token still refuses, since two journals can't publish
/// one token.
pub(super) fn write_revive_debt(registry: &Path, debt: &ReviveDebt) -> Result<()> {
    let path = debt_path(registry, &debt.published_token)?;
    if let Some(standing) = read_revive_debt(registry, &debt.published_token)? {
        if standing.same_debt(debt) {
            return Ok(());
        }
        return Err(fail(format!(
            "a different revive debt already stands for the published token of {:?} ({}); \
             refusing to overwrite the only proof of what that revive owes",
            debt.name,
            path.display()
        )));
    }
    agent::create_private_directory(
        &debts_directory(registry),
        "revive debt directory",
        false,
        false,
    )?;
    agent::atomic_json(
        &path,
        &serde_json::to_value(debt).map_err(|error| fail(error.to_string()))?,
    )?;
    agent::sync_directory(&debts_directory(registry))
}

pub(super) fn read_revive_debt(
    registry: &Path,
    published_token: &str,
) -> Result<Option<ReviveDebt>> {
    let path = debt_path(registry, published_token)?;
    match fs::read(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(fail(format!("{}: {error}", path.display()))),
        Ok(bytes) => Ok(Some(parse_revive_debt(&path, &bytes)?)),
    }
}

fn parse_revive_debt(path: &Path, bytes: &[u8]) -> Result<ReviveDebt> {
    let debt: ReviveDebt = serde_json::from_slice(bytes).map_err(|error| {
        fail(format!(
            "malformed revive debt {}: {error}; an operator removes it once the lane's edge \
             and designation stand right",
            path.display()
        ))
    })?;
    if debt.schema != DEBT_SCHEMA
        || !super::token(&debt.published_token)
        || debt.old_tokens.is_empty()
        || !debt.old_tokens.contains(&debt.archive_identity)
    {
        return Err(fail(format!(
            "malformed revive debt {}: it doesn't name a schema, a published token and the \
             old generation's token set this build can judge",
            path.display()
        )));
    }
    Ok(debt)
}

/// Every standing debt, oldest first so a lane that revived twice
/// before either debt amended settles its designation-only old debt
/// before the current generation's edge, with the published token
/// breaking a tie deterministically. A malformed marker refuses by
/// name rather than reading as no debt, which would drop the
/// amendment silently.
pub(super) fn revive_debts(registry: &Path) -> Result<Vec<ReviveDebt>> {
    let directory = debts_directory(registry);
    if !directory.exists() {
        return Ok(Vec::new());
    }
    agent::validate_private_directory(&directory, "revive debt directory", false)?;
    let mut paths = fs::read_dir(&directory)
        .map_err(|error| fail(error.to_string()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|error| fail(error.to_string()))?;
    paths.sort();
    let mut debts = Vec::new();
    for path in paths {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if file_name.starts_with('.') {
            continue;
        }
        let bytes =
            fs::read(&path).map_err(|error| fail(format!("{}: {error}", path.display())))?;
        debts.push(parse_revive_debt(&path, &bytes)?);
    }
    debts.sort_by(|left, right| {
        left.owed_at
            .total_cmp(&right.owed_at)
            .then_with(|| left.published_token.cmp(&right.published_token))
    });
    Ok(debts)
}

pub(super) fn remove_revive_debt(registry: &Path, published_token: &str) -> Result<()> {
    let path = debt_path(registry, published_token)?;
    match fs::remove_file(&path) {
        Ok(()) => agent::sync_directory(&debts_directory(registry)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(fail(format!("{}: {error}", path.display()))),
    }
}

/// What the rechecks under the amendment's locks settle a debt into.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DebtRecheck {
    /// A journal appeared, so the journal wins and the debt stands. A
    /// crash can still land between the debt write and the unlink.
    JournalStanding,
    /// No live record answers to the published token at all: the one
    /// debt that drops without an amendment, with the finding named.
    NoLiveRecord,
    /// The published token turned former, because a second revive
    /// minted again before this debt amended. The successor's debt
    /// doesn't contain the evicted token, so this one still makes the
    /// designation-only rewrite while the record answers to it.
    DesignationOnly,
    /// The published token is current: rejudge the carried edge and
    /// the designation together.
    Amend,
    /// The debt no longer stands, which a crash between the write and
    /// the removal repeats as.
    Gone,
}

/// Decide a debt from what the locks proved. `published` is where the
/// published token sits on the live record, `None` when no live record
/// answers to it.
pub(super) fn debt_recheck(
    debt_stands: bool,
    journal_standing: bool,
    published: Option<TokenPlace>,
) -> DebtRecheck {
    if !debt_stands {
        return DebtRecheck::Gone;
    }
    if journal_standing {
        return DebtRecheck::JournalStanding;
    }
    match published {
        None => DebtRecheck::NoLiveRecord,
        Some(TokenPlace::Current) => DebtRecheck::Amend,
        Some(TokenPlace::Former) => DebtRecheck::DesignationOnly,
    }
}

/// Where a token sits on a record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TokenPlace {
    Current,
    Former,
}

pub(super) fn token_place(record: &AgentRecord, token: &str) -> Option<TokenPlace> {
    if record.token == token {
        Some(TokenPlace::Current)
    } else if record.former_tokens().iter().any(|former| former == token) {
        Some(TokenPlace::Former)
    } else {
        None
    }
}

/// The form of one revive round. A journal's phase is certain only
/// under the locks, so a plain revive is a form of its own rather than
/// an ordinary round with the nonce left out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RoundForm {
    /// No departure rides along: judge under the locks first, and only
    /// a revive with no journal drops them for the evicted-token
    /// transaction.
    Plain,
    /// A severing replace round that may run the evicted-token
    /// transaction. It runs one only when no journal stands under the
    /// locks, though, since a standing journal's candidate already
    /// truncated the tokens and may already have published.
    Ordinary,
    /// A journal resume: the candidate already truncated the tokens,
    /// so the transaction never runs and the journal takes the new
    /// nonce and old token instead.
    Resume,
}

impl RoundForm {
    pub(super) fn runs_evicted_transaction(self) -> bool {
        matches!(self, Self::Ordinary)
    }
}

/// What one round of the internal revive entry answers. It never
/// recurses itself, which is what lets one outer loop own the nonce,
/// the journal and the transaction together.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum RoundOutcome {
    /// An active old record stands beside a ready journal, so the
    /// loop re-prepares and checks the nonce without the transaction.
    Resume,
    /// The candidate was abandoned; the evidence rides along for the
    /// final result, or for the error when no round is left.
    Abandoned(Value),
    /// Norce or pins didn't stand under the locks.
    Mismatch(String),
    /// No transaction judged the record under the locks at all,
    /// because the journal a round skipped it for then disappeared.
    /// A resume round is the case that matters most — the candidate
    /// it was resuming is gone, so the record wants an ordinary
    /// judgement, not another resume round with no pins to compare —
    /// and a plain or ordinary round that met the same gap simply
    /// judges again in its own form.
    Unjudged(String),
    /// The revive published, or proved whatever it was going to prove.
    Finished(Value),
}

/// The bounded loop's bookkeeping: three rounds, where moving from an
/// ordinary round to its resume round is the same round rather than
/// another, and an abandonment spends one.
#[derive(Clone, Debug)]
pub(super) struct RoundLoop {
    pub(super) form: RoundForm,
    /// Rounds already spent.
    pub(super) spent: usize,
    /// Evidence from an abandonment, kept for the final result.
    pub(super) abandoned: Option<Value>,
    /// Cleared by an abandonment, since the next attempt has no
    /// candidate to abandon.
    pub(super) abandon_candidate: bool,
    /// Whether the loop already returned to an ordinary judgement
    /// for free. One vanished journal is the same round judged
    /// again; a journal that keeps appearing and disappearing
    /// spends rounds after that, or the loop wouldn't end.
    rejudged: bool,
}

pub(super) const MAX_ROUNDS: usize = 3;

/// What the loop does next.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum NextRound {
    Run(RoundForm),
    Done(Value),
    /// No rounds left. The error carries the abandoned evidence when
    /// the last round abandoned, since there's no final result to
    /// carry it.
    Exhausted {
        reason: String,
        abandoned: Option<Value>,
    },
}

impl RoundLoop {
    pub(super) fn new(form: RoundForm, abandon_candidate: bool) -> Self {
        Self {
            form,
            spent: 0,
            abandoned: None,
            abandon_candidate,
            rejudged: false,
        }
    }

    /// Fold one outcome in. A resume round that answers `Resume` again
    /// would loop for ever, so the entry proves the nonce and proceeds
    /// under the locks it was handed; here that answer spends a round
    /// and repeats as a resume rather than being trusted.
    pub(super) fn advance(&mut self, outcome: RoundOutcome) -> NextRound {
        match outcome {
            RoundOutcome::Finished(mut result) => {
                if let Some(abandoned) = self.abandoned.take() {
                    result["abandoned_candidate"] = abandoned;
                }
                NextRound::Done(result)
            }
            RoundOutcome::Resume if self.form == RoundForm::Ordinary => {
                // The same round, in its resume form.
                self.form = RoundForm::Resume;
                NextRound::Run(self.form)
            }
            RoundOutcome::Resume => self.spend("the journal kept asking for a resume".to_owned()),
            RoundOutcome::Mismatch(reason) => self.spend(reason),
            RoundOutcome::Unjudged(reason) => {
                // Nothing was judged, so nothing mismatched. A
                // resume round goes back to a whole ordinary round
                // — departure check, evicted-token transaction and
                // pins included — and a plain or ordinary round
                // restarts its judgement, each in the round it was
                // already in. Repeating the resume form instead could only
                // meet the same missing pins, which is how one
                // vanished journal used to burn all three rounds.
                if self.form == RoundForm::Resume {
                    self.form = RoundForm::Ordinary;
                }
                if self.rejudged {
                    self.spend(reason)
                } else {
                    self.rejudged = true;
                    NextRound::Run(self.form)
                }
            }
            RoundOutcome::Abandoned(evidence) => {
                self.abandoned = Some(evidence);
                self.abandon_candidate = false;
                // An abandoned revive restarts its whole judgement: a
                // plain revive judges again from the locks, and a
                // replace returns to a whole ordinary round, nonce and
                // transaction included.
                if self.form == RoundForm::Resume {
                    self.form = RoundForm::Ordinary;
                }
                self.spend("the candidate was abandoned".to_owned())
            }
        }
    }

    fn spend(&mut self, reason: String) -> NextRound {
        self.spent += 1;
        if self.spent >= MAX_ROUNDS {
            NextRound::Exhausted {
                reason,
                abandoned: self.abandoned.clone(),
            }
        } else {
            NextRound::Run(self.form)
        }
    }
}

/// Whether a replace severs the old generation, which is the only case
/// that prepares a departure. Keeping bindings keeps the former tokens
/// whatever the policy says, and `Move` keeps the tokens and the span
/// with them.
pub(super) fn replace_severs(keep_bindings: bool, bindings: RenameBindings) -> bool {
    !keep_bindings && matches!(bindings, RenameBindings::Refuse | RenameBindings::End)
}

/// What a pure pre-lock judgement says about one exit attempt.
///
/// Today's checks aren't all reads, so the pure variant can't simply
/// run them early: it cancels no arrivals, clears no draft with keys
/// and extends no exit notes. Its abstentions matter as much as its
/// refusals, since an attempt the real checks would pass mustn't be
/// refused by the rehearsal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ExitJudgement {
    /// Prepare the departure, then let the locked pass settle it.
    Prepare,
    /// A draft the locked pass may clear, a queue the `Cancel` policy
    /// would empty, or this operation's own interrupted recycle
    /// journal. Suppressing that journal's recovery would fall into
    /// the standing-journal refusal, so it gets the draft's answer.
    LockedPassWillSettle,
    /// A `FinishFirst` arrival between the wait and the judgement:
    /// back to the wait before anything is prepared.
    WaitAgain,
    /// The `Refuse` policy, an unreadable queue or pane, a dirty slot,
    /// a draft nobody may clear. Work arriving doesn't refuse, but a
    /// refusal is an error and an unreadable poll didn't stay idle.
    Refuse,
}

/// The facts one pure judgement reads.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ExitFacts {
    pub(super) queue_unreadable: bool,
    pub(super) pane_unreadable: bool,
    pub(super) waiting: usize,
    pub(super) pending: Option<super::ReplacePending>,
    /// A composer draft stands, and force consented to clearing it.
    pub(super) draft: bool,
    pub(super) may_clear_draft: bool,
    /// This operation's own interrupted recycle journal stands.
    pub(super) own_recycle_journal: bool,
    /// The slot, screen or panel checks refused outright.
    pub(super) slot_or_screen_refusal: bool,
}

pub(super) fn judge_exit(facts: ExitFacts) -> ExitJudgement {
    use super::ReplacePending;
    if facts.queue_unreadable || facts.pane_unreadable || facts.slot_or_screen_refusal {
        return ExitJudgement::Refuse;
    }
    if facts.waiting > 0 {
        match facts.pending {
            Some(ReplacePending::Refuse) => return ExitJudgement::Refuse,
            Some(ReplacePending::FinishFirst) => return ExitJudgement::WaitAgain,
            Some(ReplacePending::Cancel) => return ExitJudgement::LockedPassWillSettle,
            None => return ExitJudgement::Refuse,
        }
    }
    if facts.draft {
        return if facts.may_clear_draft {
            ExitJudgement::LockedPassWillSettle
        } else {
            ExitJudgement::Refuse
        };
    }
    if facts.own_recycle_journal {
        return ExitJudgement::LockedPassWillSettle;
    }
    ExitJudgement::Prepare
}

/// What a standing restart journal means for a rerun's departure. The
/// reruns need opposite answers rather than one sentence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RerunDeparture {
    /// A handoff journal stands after the new token minted: clear the
    /// old token's markers, or find them gone, and prepare nobody.
    ClearOldMarkers,
    /// No active record mid-publication, or a published candidate that
    /// still owes cleanup and its debt. Nobody prepares its departure.
    PrepareNobody,
    /// An active old record beside a ready journal: re-prepare and
    /// check the nonce, without the evicted-token transaction.
    ResumeRound,
    /// An ordinary attempt, an `exiting` journal whose harness is now
    /// dead included: the exit attempt re-prepares it.
    OrdinaryRound,
}

pub(super) fn rerun_departure(
    phase: Option<&str>,
    journal_active: Option<JournalActive>,
) -> RerunDeparture {
    if phase == Some("handoff") {
        return RerunDeparture::ClearOldMarkers;
    }
    match journal_active {
        Some(JournalActive::OldRecord) => RerunDeparture::ResumeRound,
        Some(JournalActive::NoRecord | JournalActive::Published) => RerunDeparture::PrepareNobody,
        None => RerunDeparture::OrdinaryRound,
    }
}

/// What stands under a ready revive journal's name, judged under the
/// locks because only there is the phase certain.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum JournalActive {
    OldRecord,
    NoRecord,
    Published,
}

#[cfg(test)]
mod tests {
    use super::super::ReplacePending;
    use super::*;

    fn run(form: RoundForm, outcomes: Vec<RoundOutcome>) -> (RoundLoop, Vec<NextRound>) {
        let mut rounds = RoundLoop::new(form, true);
        let mut seen = Vec::new();
        for outcome in outcomes {
            let next = rounds.advance(outcome);
            let done = !matches!(next, NextRound::Run(_));
            seen.push(next);
            if done {
                break;
            }
        }
        (rounds, seen)
    }

    #[test]
    fn a_resume_mismatch_repeats_as_a_resume_and_spends_a_round() {
        let (rounds, seen) = run(
            RoundForm::Resume,
            vec![RoundOutcome::Mismatch("nonce gone".to_owned())],
        );
        assert_eq!(seen, vec![NextRound::Run(RoundForm::Resume)]);
        assert_eq!(rounds.spent, 1);
        assert!(!rounds.form.runs_evicted_transaction());
    }

    #[test]
    fn ordinary_to_resume_is_the_same_round_and_a_resume_finishes() {
        let (rounds, seen) = run(
            RoundForm::Ordinary,
            vec![
                RoundOutcome::Resume,
                RoundOutcome::Finished(json!({"revived": true})),
            ],
        );
        assert_eq!(seen[0], NextRound::Run(RoundForm::Resume));
        assert_eq!(rounds.spent, 0, "the resume form isn't another round");
        assert!(matches!(seen[1], NextRound::Done(_)));
    }

    #[test]
    fn a_resume_that_asks_again_cannot_loop_for_ever() {
        let (_, seen) = run(
            RoundForm::Resume,
            vec![
                RoundOutcome::Resume,
                RoundOutcome::Resume,
                RoundOutcome::Resume,
            ],
        );
        assert!(matches!(seen[2], NextRound::Exhausted { .. }));
    }

    #[test]
    fn abandonment_spends_a_round_clears_the_flag_and_keeps_its_evidence() {
        let evidence = json!({"candidate": "dead", "pane": "p1"});
        let (rounds, seen) = run(
            RoundForm::Resume,
            vec![
                RoundOutcome::Abandoned(evidence.clone()),
                RoundOutcome::Finished(json!({"revived": true})),
            ],
        );
        assert_eq!(
            seen[0],
            NextRound::Run(RoundForm::Ordinary),
            "a whole ordinary round"
        );
        assert!(!rounds.abandon_candidate);
        match &seen[1] {
            NextRound::Done(result) => assert_eq!(result["abandoned_candidate"], evidence),
            other => panic!("expected done, got {other:?}"),
        }
    }

    #[test]
    fn a_third_round_abandonment_carries_its_evidence_in_the_error() {
        let evidence = json!({"candidate": "dead"});
        let (_, seen) = run(
            RoundForm::Ordinary,
            vec![
                RoundOutcome::Mismatch("pins".to_owned()),
                RoundOutcome::Mismatch("pins".to_owned()),
                RoundOutcome::Abandoned(evidence.clone()),
            ],
        );
        match &seen[2] {
            NextRound::Exhausted { abandoned, .. } => {
                assert_eq!(abandoned.as_ref(), Some(&evidence))
            }
            other => panic!("expected exhausted, got {other:?}"),
        }
    }

    #[test]
    fn a_plain_abandonment_restarts_the_whole_judgement() {
        let (_, seen) = run(RoundForm::Plain, vec![RoundOutcome::Abandoned(json!({}))]);
        assert_eq!(seen, vec![NextRound::Run(RoundForm::Plain)]);
    }

    #[test]
    fn a_resume_round_whose_journal_disappears_judges_ordinarily() {
        // The resume form runs no transaction, so a journal that
        // goes away under it leaves no pins at all. Repeating that
        // form met the same missing pins until the rounds ran out;
        // the loop goes back to a whole ordinary round instead, in
        // the round it was already in.
        let (rounds, seen) = run(
            RoundForm::Resume,
            vec![
                RoundOutcome::Unjudged("the journal went away".to_owned()),
                RoundOutcome::Finished(json!({"revived": true})),
            ],
        );
        assert_eq!(seen[0], NextRound::Run(RoundForm::Ordinary));
        assert_eq!(rounds.spent, 0, "the rejudgement isn't another round");
        assert!(
            rounds.form.runs_evicted_transaction(),
            "the ordinary round judges the record it will mint from"
        );
        assert!(matches!(seen[1], NextRound::Done(_)));

        // A journal that keeps appearing and disappearing still
        // ends: only the first return to an ordinary judgement is
        // free, and the plain form restarts its own judgement.
        let (rounds, seen) = run(
            RoundForm::Resume,
            vec![
                RoundOutcome::Unjudged("gone".to_owned()),
                RoundOutcome::Resume,
                RoundOutcome::Unjudged("gone again".to_owned()),
                RoundOutcome::Unjudged("gone again".to_owned()),
                RoundOutcome::Unjudged("gone again".to_owned()),
            ],
        );
        assert_eq!(seen[2], NextRound::Run(RoundForm::Ordinary));
        assert!(matches!(seen[4], NextRound::Exhausted { .. }), "{seen:?}");
        assert_eq!(rounds.spent, MAX_ROUNDS);
        let (rounds, seen) = run(
            RoundForm::Plain,
            vec![RoundOutcome::Unjudged("gone".to_owned())],
        );
        assert_eq!(seen, vec![NextRound::Run(RoundForm::Plain)]);
        assert_eq!(rounds.spent, 0);
    }

    #[test]
    fn only_a_severing_replace_prepares() {
        assert!(replace_severs(false, RenameBindings::Refuse));
        assert!(replace_severs(false, RenameBindings::End));
        assert!(
            !replace_severs(false, RenameBindings::Move),
            "Move keeps the span"
        );
        for bindings in [
            RenameBindings::Refuse,
            RenameBindings::Move,
            RenameBindings::End,
        ] {
            assert!(
                !replace_severs(true, bindings),
                "--keep-bindings keeps the tokens"
            );
        }
    }

    #[test]
    fn debt_rechecks_settle_by_what_the_locks_proved() {
        assert_eq!(debt_recheck(false, false, None), DebtRecheck::Gone);
        assert_eq!(
            debt_recheck(true, true, Some(TokenPlace::Current)),
            DebtRecheck::JournalStanding,
            "a standing journal wins in every case"
        );
        assert_eq!(debt_recheck(true, false, None), DebtRecheck::NoLiveRecord);
        assert_eq!(
            debt_recheck(true, false, Some(TokenPlace::Former)),
            DebtRecheck::DesignationOnly
        );
        assert_eq!(
            debt_recheck(true, false, Some(TokenPlace::Current)),
            DebtRecheck::Amend
        );
    }

    #[test]
    fn the_pure_judgement_lets_the_locked_pass_settle_what_it_may() {
        let base = ExitFacts::default();
        assert_eq!(judge_exit(base), ExitJudgement::Prepare);
        assert_eq!(
            judge_exit(ExitFacts {
                draft: true,
                may_clear_draft: true,
                ..base
            }),
            ExitJudgement::LockedPassWillSettle
        );
        assert_eq!(
            judge_exit(ExitFacts {
                draft: true,
                ..base
            }),
            ExitJudgement::Refuse
        );
        assert_eq!(
            judge_exit(ExitFacts {
                own_recycle_journal: true,
                ..base
            }),
            ExitJudgement::LockedPassWillSettle
        );
        for (pending, expected) in [
            (ReplacePending::Cancel, ExitJudgement::LockedPassWillSettle),
            (ReplacePending::FinishFirst, ExitJudgement::WaitAgain),
            (ReplacePending::Refuse, ExitJudgement::Refuse),
        ] {
            assert_eq!(
                judge_exit(ExitFacts {
                    waiting: 2,
                    pending: Some(pending),
                    ..base
                }),
                expected,
                "{pending:?}"
            );
        }
        assert_eq!(
            judge_exit(ExitFacts {
                queue_unreadable: true,
                ..base
            }),
            ExitJudgement::Refuse
        );
        assert_eq!(
            judge_exit(ExitFacts {
                pane_unreadable: true,
                ..base
            }),
            ExitJudgement::Refuse
        );
        assert_eq!(
            judge_exit(ExitFacts {
                slot_or_screen_refusal: true,
                ..base
            }),
            ExitJudgement::Refuse
        );
    }

    #[test]
    fn reruns_get_opposite_answers() {
        assert_eq!(
            rerun_departure(Some("handoff"), Some(JournalActive::OldRecord)),
            RerunDeparture::ClearOldMarkers,
            "a handoff rerun prepares nobody"
        );
        assert_eq!(
            rerun_departure(Some("exited"), Some(JournalActive::OldRecord)),
            RerunDeparture::ResumeRound
        );
        assert_eq!(
            rerun_departure(Some("exited"), Some(JournalActive::NoRecord)),
            RerunDeparture::PrepareNobody
        );
        assert_eq!(
            rerun_departure(Some("exited"), Some(JournalActive::Published)),
            RerunDeparture::PrepareNobody
        );
        assert_eq!(
            rerun_departure(Some("exiting"), None),
            RerunDeparture::OrdinaryRound
        );
        assert_eq!(rerun_departure(None, None), RerunDeparture::OrdinaryRound);
    }

    #[test]
    fn a_debt_round_trips_and_a_different_one_refuses() {
        let directory = std::env::temp_dir().join(format!(
            "agentctl-revive-debt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let debt = ReviveDebt {
            schema: DEBT_SCHEMA.to_owned(),
            name: "lane".to_owned(),
            journal: "old-token.json".to_owned(),
            published_token: "new-token".to_owned(),
            archive_identity: "old-token".to_owned(),
            old_tokens: vec!["old-token".to_owned(), "older".to_owned()],
            owed_at: 1.5,
            unknown: Default::default(),
        };
        write_revive_debt(&directory, &debt).unwrap();
        write_revive_debt(&directory, &debt).unwrap();
        assert_eq!(revive_debts(&directory).unwrap(), vec![debt.clone()]);
        let mut different = debt.clone();
        different.old_tokens.pop();
        assert!(write_revive_debt(&directory, &different).is_err());
        remove_revive_debt(&directory, "new-token").unwrap();
        remove_revive_debt(&directory, "new-token").unwrap();
        assert!(revive_debts(&directory).unwrap().is_empty());
        let _ = fs::remove_dir_all(&directory);
    }
}
