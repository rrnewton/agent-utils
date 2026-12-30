//! A [`Summarizer`] for tests that counts, records, and can refuse.
//!
//! The three assertions #49 turns on are all about how OFTEN the summariser is called — never for
//! a short message, once for a repeated request, again after the policy or the content changes —
//! and none of them can be made against a backend that does not count. This one does, and it can
//! be made to fail, which is what supplies the controls.

use std::sync::Mutex;

use async_trait::async_trait;

use super::threads::{ThreadNaming, ThreadRequest};
use super::{Summarizer, Summary, SummaryError, SummaryRequest};

/// What one call was asked to summarise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedRequest {
    /// The text of the message it was given.
    pub target: String,
    /// How many context messages rode along.
    pub context: usize,
    /// The width it was asked for.
    pub target_chars: usize,
    /// EXACTLY what a model backend would have sent — [`super::SummaryRequest::prompt`], captured
    /// rather than rebuilt. A test that constructs the prompt itself proves only that the test
    /// can build a fence; this proves the summariser was handed one.
    pub prompt: String,
}

/// A summariser that answers with a fixed shape and remembers being asked.
#[derive(Debug, Default)]
pub struct FakeSummarizer {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    requests: Vec<RecordedRequest>,
    fail_next: Option<String>,
    answer: Option<String>,
    sentence: Option<String>,
    names_threads: bool,
    threads: Vec<String>,
    prompts: Vec<(String, String)>,
    prompt_answers: Vec<String>,
    prompt_winners: Vec<super::CallWinner>,
    prompt_errors: Vec<Option<SummaryError>>,
    discuss_script: Vec<super::discuss::ModelStep>,
    discuss_steps: usize,
}

impl FakeSummarizer {
    /// A fresh one.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many times it has actually been asked to produce a summary.
    #[must_use]
    pub fn calls(&self) -> usize {
        self.lock().requests.len()
    }

    /// Everything it was asked, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.lock().requests.clone()
    }

    /// A fake that also names threads, answering `thread-N` and `thread summary #N`.
    ///
    /// Separate from [`FakeSummarizer::new`] on purpose: a backend that names threads makes every
    /// write-scope thread-list read queue background work that reads the chat provider, and the
    /// many tests that count provider reads must not inherit that.
    #[must_use]
    pub fn naming_threads() -> Self {
        let fake = Self::default();
        fake.lock().names_threads = true;
        fake
    }

    /// The prompt of every thread it was asked to name, in order.
    #[must_use]
    pub fn thread_prompts(&self) -> Vec<String> {
        self.lock().threads.clone()
    }

    /// Answer every summary with `reply`, run through what the shipped backends run a reply
    /// through ([`super::agent::plain_uncut`]), instead of the numbered `summary #N`.
    /// `#208 persistent-cache`: the tests of where an answer is cut need one longer than the cap.
    pub fn answer_with(&self, reply: &str) {
        self.lock().answer = Some(reply.to_owned());
    }

    /// Answer every thread naming with `sentence` as its second line, read through what the shipped
    /// backends read a naming through ([`super::threads::parse_thread_answer`]), instead of the
    /// numbered `thread summary #N`. The name is still `thread-N`. `#208 persistent-cache`: the
    /// tests of where a sentence is cut need one longer than the cap.
    pub fn name_with(&self, sentence: &str) {
        self.lock().sentence = Some(sentence.to_owned());
    }

    /// Make the next call fail. One-shot, so recovery is testable too.
    pub fn fail_next(&self, why: &str) {
        self.lock().fail_next = Some(why.to_owned());
    }

    /// Every `(system, prompt)` [`Summarizer::complete_prompt`] was handed, in order.
    /// `catchup-side-agent`: the Discuss tests' seam — exactly what a model would be shown.
    #[must_use]
    pub fn prompt_calls(&self) -> Vec<(String, String)> {
        self.lock().prompts.clone()
    }

    /// Answer successive prompt calls with `answers`, in order, before the
    /// fixed answer or numbered reply. A daily run asks for a summary, then
    /// glossary definitions, and one fixed reply can't tell those apart.
    pub fn answer_prompts_with(&self, answers: Vec<String>) {
        self.lock().prompt_answers = answers;
    }

    /// Name who answered successive prompt calls, in order
    /// (`#3457`), dialect included. A call past the script keeps
    /// the fake's own backend and no model, which is what an
    /// unnamed winner looks like rather than a configured name
    /// standing in. Only a call that answered spends one.
    pub fn script_prompt_winners(&self, winners: Vec<super::CallWinner>) {
        self.lock().prompt_winners = winners;
    }

    /// Fail successive prompt calls, in order, where an entry stands
    /// (`#3457`). `fail_next` can only fail the first call a test
    /// makes, and the interesting failure is often the second — a
    /// scope retry whose first attempt answered, say, where the
    /// winner a caller already holds mustn't stand for an error.
    /// A failed call still counts as a prompt call and spends no
    /// scripted answer or winner.
    pub fn script_prompt_errors(&self, errors: Vec<Option<SummaryError>>) {
        self.lock().prompt_errors = errors;
    }

    /// Script the Discuss tool loop's model steps, in order. `#1356 discuss-readonly-tools`.
    pub fn script_discuss(&self, steps: Vec<super::discuss::ModelStep>) {
        self.lock().discuss_script = steps;
    }

    /// How many tool-loop steps this fake has taken.
    #[must_use]
    pub fn discuss_steps(&self) -> usize {
        self.lock().discuss_steps
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl Summarizer for FakeSummarizer {
    fn describe(&self) -> &'static str {
        "an in-memory summariser that counts its calls"
    }

    // Deliberately the SHIPPED slug rather than one of its own: the cache tests substitute this
    // for the real summariser, and a "fake" slug would move every key they exercise off the
    // production prefix while leaving all of them green.
    //
    // It borrows the slug and not the whole key: this fake takes the DEFAULT `policy_input`, so
    // the hash after the prefix is not the one a deployment writes. What the shipped key really
    // is, is pinned by `policy_version_for`'s own tests and by the startup sweep test, not here.
    fn backend(&self) -> &'static str {
        super::agent::BACKEND
    }

    fn names_threads(&self) -> bool {
        self.lock().names_threads
    }

    async fn name_thread(&self, request: &ThreadRequest<'_>) -> Result<ThreadNaming, SummaryError> {
        let mut state = self.lock();
        if !state.names_threads {
            return Err(SummaryError::NotConfigured("summaries.llm"));
        }
        if let Some(why) = state.fail_next.take() {
            return Err(SummaryError::Transport(why));
        }
        state.threads.push(request.prompt().to_owned());
        let n = state.threads.len();
        if let Some(sentence) = &state.sentence {
            return super::threads::parse_thread_answer(
                &format!("thread-{n}\n{sentence}"),
                request.sentence_chars,
            );
        }
        Ok(ThreadNaming {
            slug: format!("thread-{n}"),
            sentence: format!("thread summary #{n}"),
            cut_at: None,
        })
    }

    async fn complete_prompt(&self, system: &str, prompt: &str) -> Result<String, SummaryError> {
        let mut state = self.lock();
        if let Some(why) = state.fail_next.take() {
            return Err(SummaryError::Transport(why));
        }
        state.prompts.push((system.to_owned(), prompt.to_owned()));
        if !state.prompt_errors.is_empty() {
            if let Some(why) = state.prompt_errors.remove(0) {
                return Err(why);
            }
        }
        if !state.prompt_answers.is_empty() {
            return Ok(state.prompt_answers.remove(0));
        }
        if let Some(reply) = &state.answer {
            // Whole, as the shipped backends return a prompt answer: no flattening, no cap.
            return Ok(reply.clone());
        }
        Ok(format!("catchup #{}", state.prompts.len()))
    }

    async fn complete_prompt_with_meta(
        &self,
        system: &str,
        prompt: &str,
    ) -> Result<super::PromptCompletion, SummaryError> {
        let text = self.complete_prompt(system, prompt).await?;
        let winner = {
            let mut state = self.lock();
            if state.prompt_winners.is_empty() {
                super::CallWinner {
                    backend: self.backend().to_owned(),
                    dialect: None,
                    model: None,
                }
            } else {
                state.prompt_winners.remove(0)
            }
        };
        Ok(super::PromptCompletion {
            text,
            backend: winner.backend,
            dialect: winner.dialect,
            model: winner.model,
        })
    }

    async fn complete_followup(
        &self,
        system: &str,
        prompt: &str,
        tools: &[super::discuss::ToolSpec],
        executor: &dyn super::discuss::DiscussExecutor,
    ) -> Result<String, SummaryError> {
        if self.lock().discuss_script.is_empty() {
            return self.complete_prompt(system, prompt).await;
        }
        self.lock()
            .prompts
            .push((system.to_owned(), prompt.to_owned()));
        super::discuss::run_discuss_loop(self, executor, system, prompt, tools).await
    }

    async fn summarize(&self, request: &SummaryRequest<'_>) -> Result<Summary, SummaryError> {
        let mut state = self.lock();
        if let Some(why) = state.fail_next.take() {
            return Err(SummaryError::Transport(why));
        }
        state.requests.push(RecordedRequest {
            target: request.target.content.clone(),
            context: request.context.len(),
            target_chars: request.target_chars,
            prompt: request.prompt().to_owned(),
        });
        if let Some(reply) = &state.answer {
            let (text, cut_at) = super::agent::plain_uncut(reply, request.target_chars);
            return Ok(Summary { text, cut_at });
        }
        // Deliberately NOT the message text: a fake that echoed its input would let a caller that
        // returned the raw message pass as one that summarised it.
        Ok(Summary {
            text: format!("summary #{}", state.requests.len()),
            cut_at: None,
        })
    }
}

#[async_trait]
impl super::discuss::DiscussModel for FakeSummarizer {
    async fn discuss_step(
        &self,
        _system: &str,
        _history: &[super::discuss::ToolMessage],
        _tools: &[super::discuss::ToolSpec],
    ) -> Result<super::discuss::ModelStep, SummaryError> {
        let mut state = self.lock();
        state.discuss_steps += 1;
        if state.discuss_script.is_empty() {
            let reply = state.answer.clone();
            return Ok(super::discuss::ModelStep::Text(
                reply.unwrap_or_else(|| "catchup answer".to_owned()),
            ));
        }
        Ok(state.discuss_script.remove(0))
    }
}
