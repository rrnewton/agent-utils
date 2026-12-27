//! Speech already paid for, held in memory so that hearing it again costs nothing.
//!
//! `#683 elevenlabs-credits`. A jump within a message, a second tap and a retry all ask for words the
//! voice service has just been paid to say. On December 27, 2026 a third of the characters sent to
//! it were such repeats, nearly all of them jumps. So each answer is recorded as it arrives, and the
//! same words at the same settings are played from the recording.
//!
//! The service is paid when it is asked, not when the reader listens. A reader who jumps away
//! part-way therefore does not stop the recording: it runs to its end, and a jump back joins it.
//! Only whole audio with something to hear in it is kept. A failed or silent answer is forgotten at
//! once, so trying again really asks again.
//!
//! The audio is somebody's message, spoken. It is held in memory only, for [`MAX_AGE`] at most and
//! [`MAX_BYTES`] in all, and [`HeldAudio::clear`] drops it when the store is erased.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt as _;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::speech::{SpeechError, SpeechStream};

/// How long finished audio is held.
pub const MAX_AGE: Duration = Duration::from_secs(30 * 60);

/// How much finished audio is held in all: about 23 minutes of speech at 24 kHz. The audio heard
/// longest ago goes first.
pub const MAX_BYTES: usize = 64 * 1024 * 1024;

/// An unfinished recording that has been quiet this long is not joined: a reader trying again after
/// silence must reach the voice service, not wait on the request that went quiet.
const STALLED: Duration = Duration::from_secs(4);

/// What was said and how. The voice, model and format are the owning provider's fixed settings, so
/// a holder must never be shared between two providers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    text: String,
    speed: Option<u64>,
}

impl Said {
    /// `text` at exactly `speed`; no speed and normal speed are different requests.
    #[must_use]
    pub fn new(text: &str, speed: Option<f64>) -> Self {
        Self {
            text: text.to_owned(),
            speed: speed.map(f64::to_bits),
        }
    }
}

#[derive(Clone)]
struct Head {
    content_type: String,
    preamble: Option<Bytes>,
    voice: Option<String>,
}

struct Progress {
    head: Option<Head>,
    chunks: Vec<Bytes>,
    end: Option<Result<(), SpeechError>>,
    last: Instant,
}

/// One answer, as far as it has arrived. Any number of readers follow it from its beginning.
struct Recording {
    progress: watch::Sender<Progress>,
}

impl Recording {
    fn new() -> Self {
        Self {
            progress: watch::Sender::new(Progress {
                head: None,
                chunks: Vec::new(),
                end: None,
                last: Instant::now(),
            }),
        }
    }

    fn update(&self, change: impl FnOnce(&mut Progress)) {
        self.progress.send_modify(|progress| {
            change(progress);
            progress.last = Instant::now();
        });
    }

    fn bytes(&self) -> usize {
        self.progress.borrow().chunks.iter().map(Bytes::len).sum()
    }

    fn worth_joining(&self) -> bool {
        let progress = self.progress.borrow();
        progress.end.is_some() || progress.last.elapsed() < STALLED
    }

    /// Whether it arrived whole and says something.
    fn worth_keeping(&self) -> bool {
        let progress = self.progress.borrow();
        matches!(progress.end, Some(Ok(())))
            && progress
                .chunks
                .iter()
                .any(|chunk| chunk.iter().any(|b| *b != 0))
    }

    /// This recording from its beginning, following it to its end if it is still arriving.
    async fn play(self: Arc<Self>, held: bool) -> Result<SpeechStream, SpeechError> {
        let mut changes = self.progress.subscribe();
        let head = loop {
            {
                let progress = changes.borrow_and_update();
                if let Some(head) = &progress.head {
                    break head.clone();
                }
                if let Some(Err(error)) = &progress.end {
                    return Err(error.clone());
                }
            }
            if changes.changed().await.is_err() {
                return Err(broken_off());
            }
        };
        // `self` travels with the reader, so audio dropped from the holder still plays out.
        let chunks =
            futures_util::stream::unfold(Some((self, changes, 0_usize)), |state| async move {
                let (recording, mut changes, at) = state?;
                loop {
                    {
                        let progress = changes.borrow_and_update();
                        if let Some(chunk) = progress.chunks.get(at) {
                            let chunk = chunk.clone();
                            drop(progress);
                            return Some((Ok(chunk), Some((recording, changes, at + 1))));
                        }
                        match &progress.end {
                            Some(Ok(())) => return None,
                            Some(Err(error)) => return Some((Err(error.clone()), None)),
                            None => {}
                        }
                    }
                    if changes.changed().await.is_err() {
                        return Some((Err(broken_off()), None));
                    }
                }
            })
            .boxed();
        Ok(SpeechStream {
            content_type: head.content_type,
            preamble: head.preamble,
            voice: head.voice,
            session: None,
            held,
            chunks,
        })
    }
}

fn broken_off() -> SpeechError {
    SpeechError::Backend {
        code: "speech_no_audio",
        detail: "the speech request ended without an answer".to_owned(),
    }
}

/// Ends a recording whose task was dropped or panicked, so that no reader waits for ever.
struct EndsWith(Arc<Recording>);

impl Drop for EndsWith {
    fn drop(&mut self) {
        if self.0.progress.borrow().end.is_none() {
            self.0
                .update(|progress| progress.end = Some(Err(broken_off())));
        }
    }
}

/// The recordings one provider holds, the one heard longest ago first.
pub struct HeldAudio {
    held: Mutex<VecDeque<(Said, Arc<Recording>)>>,
    max_age: Duration,
    max_bytes: usize,
}

impl Default for HeldAudio {
    fn default() -> Self {
        Self::with_limits(MAX_AGE, MAX_BYTES)
    }
}

impl HeldAudio {
    /// A holder with its own limits, for tests; a server uses [`HeldAudio::default`].
    #[must_use]
    pub fn with_limits(max_age: Duration, max_bytes: usize) -> Self {
        Self {
            held: Mutex::new(VecDeque::new()),
            max_age,
            max_bytes,
        }
    }

    fn lock(&self) -> MutexGuard<'_, VecDeque<(Said, Arc<Recording>)>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drop everything. What is still arriving is not kept when it ends.
    pub fn clear(&self) {
        self.lock().clear();
    }

    fn forget(&self, recording: &Arc<Recording>) {
        self.lock().retain(|(_, one)| !Arc::ptr_eq(one, recording));
    }

    fn make_room(&self) {
        let mut held = self.lock();
        let mut bytes: usize = held.iter().map(|(_, one)| one.bytes()).sum();
        while bytes > self.max_bytes {
            let Some((_, oldest)) = held.pop_front() else {
                return;
            };
            bytes -= oldest.bytes();
        }
    }

    /// Play `said` from what is held, or `ask` for it and hold the answer.
    ///
    /// # Errors
    /// What the voice service answered, to everyone waiting on that request.
    pub async fn play<A>(self: &Arc<Self>, said: Said, ask: A) -> Result<SpeechStream, SpeechError>
    where
        A: Future<Output = Result<SpeechStream, SpeechError>> + Send + 'static,
    {
        let (recording, held) = {
            let mut all = self.lock();
            let found = all
                .iter()
                .position(|(one, _)| *one == said)
                .and_then(|at| all.remove(at))
                .filter(|(_, recording)| recording.worth_joining());
            let held = found.is_some();
            let recording = found.map_or_else(|| Arc::new(Recording::new()), |(_, one)| one);
            all.push_back((said, Arc::clone(&recording)));
            (recording, held)
        };
        if !held {
            tokio::spawn(Arc::clone(self).record(Arc::clone(&recording), ask));
        }
        recording.play(held).await
    }

    async fn record<A>(self: Arc<Self>, recording: Arc<Recording>, ask: A)
    where
        A: Future<Output = Result<SpeechStream, SpeechError>> + Send,
    {
        {
            let ends = EndsWith(Arc::clone(&recording));
            let end = async {
                let mut stream = ask.await?;
                recording.update(|progress| {
                    progress.head = Some(Head {
                        content_type: stream.content_type,
                        preamble: stream.preamble,
                        voice: stream.voice,
                    });
                });
                while let Some(chunk) = stream.chunks.next().await {
                    let chunk = chunk?;
                    recording.update(|progress| progress.chunks.push(chunk));
                }
                Ok(())
            }
            .await;
            recording.update(|progress| progress.end = Some(end));
            drop(ends);
        }
        if recording.worth_keeping() {
            self.make_room();
            tokio::time::sleep(self.max_age).await;
        }
        self.forget(&recording);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc;

    fn stream_of(chunks: mpsc::UnboundedReceiver<Result<Bytes, SpeechError>>) -> SpeechStream {
        SpeechStream {
            content_type: "audio/wav".to_owned(),
            preamble: Some(Bytes::from_static(b"head")),
            voice: None,
            session: None,
            held: false,
            chunks: futures_util::stream::unfold(chunks, |mut chunks| async move {
                chunks.recv().await.map(|chunk| (chunk, chunks))
            })
            .boxed(),
        }
    }

    /// A voice service that counts what it is asked, and answers each with `audio`.
    async fn ask(
        held: &Arc<HeldAudio>,
        asked: &Arc<AtomicUsize>,
        said: Said,
        audio: &[&'static [u8]],
    ) -> SpeechStream {
        let (send, chunks) = mpsc::unbounded_channel();
        for one in audio {
            send.send(Ok(Bytes::from_static(one))).expect("queued");
        }
        let asked = Arc::clone(asked);
        held.play(said, async move {
            asked.fetch_add(1, Ordering::SeqCst);
            Ok(stream_of(chunks))
        })
        .await
        .expect("plays")
    }

    async fn whole(mut stream: SpeechStream) -> Vec<u8> {
        let mut audio = Vec::new();
        while let Some(chunk) = stream.chunks.next().await {
            audio.extend_from_slice(&chunk.expect("audio"));
        }
        audio
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn the_same_words_at_the_same_settings_are_asked_for_once() {
        let held = Arc::new(HeldAudio::default());
        let asked = Arc::new(AtomicUsize::new(0));
        for (nth, speed, expected) in [
            (1, Some(1.0), 1),
            (2, Some(1.0), 1),
            (3, Some(1.5), 2),
            (4, None, 3),
            (5, Some(1.5), 3),
        ] {
            let stream = ask(
                &held,
                &asked,
                Said::new("words", speed),
                &[&[1, 2], &[3, 4]],
            )
            .await;
            assert_eq!(stream.preamble.as_deref(), Some(&b"head"[..]));
            assert_eq!(whole(stream).await, [1, 2, 3, 4], "ask {nth}");
            assert_eq!(asked.load(Ordering::SeqCst), expected, "ask {nth}");
        }
        whole(ask(&held, &asked, Said::new("word", None), &[&[1, 2]]).await).await;
        assert_eq!(asked.load(Ordering::SeqCst), 4, "other words are asked for");
    }

    /// The jump: the reader leaves while the audio is still arriving, and comes back.
    #[tokio::test]
    async fn a_reader_who_leaves_part_way_comes_back_to_the_same_audio() {
        let held = Arc::new(HeldAudio::default());
        let said = Said::new("words", None);
        let (send, chunks) = mpsc::unbounded_channel();
        let mut first = held
            .play(said.clone(), async move { Ok(stream_of(chunks)) })
            .await
            .expect("plays");
        assert!(!first.held);
        send.send(Ok(Bytes::from_static(&[1, 2]))).expect("sent");
        assert!(first.chunks.next().await.is_some());
        drop(first);
        let back = held
            .play(said, async { panic!("asked again") })
            .await
            .expect("joins");
        assert!(back.held);
        send.send(Ok(Bytes::from_static(&[3, 4])))
            .expect("the recording outlived its reader");
        drop(send);
        assert_eq!(whole(back).await, [1, 2, 3, 4]);
    }

    #[tokio::test]
    async fn failed_and_silent_audio_is_asked_for_again() {
        let held = Arc::new(HeldAudio::default());
        let asked = Arc::new(AtomicUsize::new(0));
        let said = Said::new("words", None);
        whole(ask(&held, &asked, said.clone(), &[&[0, 0]]).await).await;
        settle().await;
        let (send, chunks) = mpsc::unbounded_channel();
        send.send(Ok(Bytes::from_static(&[1, 2]))).expect("sent");
        send.send(Err(broken_off())).expect("sent");
        let mut cut = held
            .play(said.clone(), async move { Ok(stream_of(chunks)) })
            .await
            .expect("begins");
        assert!(!cut.held, "silence was held");
        assert!(cut.chunks.next().await.expect("audio").is_ok());
        assert!(cut.chunks.next().await.expect("failure").is_err());
        assert!(cut.chunks.next().await.is_none());
        settle().await;
        let refused = held
            .play(said.clone(), async { Err(SpeechError::Empty) })
            .await;
        assert!(matches!(refused, Err(SpeechError::Empty)));
        settle().await;
        whole(ask(&held, &asked, said, &[&[1, 2]]).await).await;
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_that_went_quiet_is_not_joined() {
        let held = Arc::new(HeldAudio::default());
        let said = Said::new("words", None);
        let quiet = Arc::clone(&held);
        let waiting = said.clone();
        let stuck =
            tokio::spawn(async move { quiet.play(waiting, std::future::pending()).await.is_ok() });
        settle().await;
        tokio::time::advance(STALLED).await;
        let asked = Arc::new(AtomicUsize::new(0));
        assert!(!ask(&held, &asked, said, &[&[1, 2]]).await.held);
        stuck.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn held_audio_is_limited_by_age_and_size_and_can_be_cleared() {
        let held = Arc::new(HeldAudio::with_limits(Duration::from_secs(60), 4));
        let asked = Arc::new(AtomicUsize::new(0));
        let [a, b, c] = ["a", "b", "c"].map(|text| Said::new(text, None));
        for said in [&a, &b, &a, &c] {
            whole(ask(&held, &asked, said.clone(), &[&[1, 2]]).await).await;
            settle().await;
        }
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        assert!(ask(&held, &asked, a.clone(), &[]).await.held, "just heard");
        assert!(ask(&held, &asked, c.clone(), &[]).await.held, "the newest");
        assert_eq!(held.lock().len(), 2, "the one heard longest ago went");
        tokio::time::sleep(Duration::from_secs(61)).await;
        assert!(held.lock().is_empty(), "nothing outlives its age");
        whole(ask(&held, &asked, a.clone(), &[&[1, 2]]).await).await;
        held.clear();
        assert!(!ask(&held, &asked, a, &[&[1, 2]]).await.held);
    }
}
