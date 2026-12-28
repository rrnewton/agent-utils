//! Read-aloud through an ordered chain of voice providers.
//!
//! `#563 read-aloud-fallback-chain`. The owner asked for two options on
//! text-to-speech so reading keeps working when one voice stack is down:
//! a deployment names an ordered list (for example local, then Wit.ai,
//! then the conversational voice stack), and a block that one provider
//! refuses — an explicit error, or audio that says nothing — is spoken
//! by the next. The reader is told which voice actually spoke, per block,
//! through [`SpeechStream::voice`] and the `x-read-aloud-voice` response
//! header.
//!
//! One rule keeps this honest: fallback happens BEFORE any audio reaches
//! the reader. A provider whose stream fails mid-block cannot be replaced
//! inaudibly, so that failure stays loud exactly as it is for a single
//! provider. Empty text is not a provider failure and never falls
//! through: there is nothing for the next voice to say either.

use std::sync::Arc;

use async_trait::async_trait;

use crate::speech::{
    Catalogue, Description, Speech, SpeechError, SpeechProvider, SpeechStream, VoiceInfo,
};

/// An ordered set of providers tried in turn for each block.
pub struct ChainSpeech {
    providers: Vec<Arc<dyn SpeechProvider>>,
}

impl ChainSpeech {
    /// Build a chain from at least one provider, in trying order.
    ///
    /// # Panics
    ///
    /// Panics when `providers` is empty: a chain with no voice is a
    /// configuration error the caller must not be able to build.
    #[must_use]
    pub fn new(providers: Vec<Arc<dyn SpeechProvider>>) -> Self {
        assert!(!providers.is_empty(), "a voice chain needs a provider");
        Self { providers }
    }

    /// The providers in trying order.
    #[must_use]
    pub fn providers(&self) -> &[Arc<dyn SpeechProvider>] {
        &self.providers
    }
}

#[async_trait]
impl SpeechProvider for ChainSpeech {
    fn describe(&self) -> Description {
        let first = self.providers[0].describe();
        Description {
            backend: first.backend,
            label: first.label.clone(),
            playback: first.playback,
            local_only: first.local_only,
            // Any of them may be the one that speaks, so only what every voice that takes a pace can
            // deliver is offered. A first voice that takes none leaves nothing to set.
            pacing: first.pacing.and_then(|pacing| {
                self.providers
                    .iter()
                    .filter_map(|provider| provider.describe().pacing)
                    .try_fold(pacing, crate::speech::Pacing::shared)
            }),
            chain: self
                .providers
                .iter()
                .map(|provider| provider.describe().label)
                .collect(),
        }
    }

    async fn warm_up(&self) -> Result<(), SpeechError> {
        // Warm the first voice that will warm: preparation must not fail
        // the read because a fallback further down is asleep.
        let mut last: Option<SpeechError> = None;
        for provider in &self.providers {
            match provider.warm_up().await {
                Ok(()) => return Ok(()),
                Err(error) => last = Some(error),
            }
        }
        Err(last.expect("a chain has a provider"))
    }

    async fn speak(&self, text: &str, speed: Option<f64>) -> Result<Speech, SpeechError> {
        self.speak_voiced(text, speed, None)
            .await
            .map(|(audio, _)| audio)
    }

    async fn speak_voiced(
        &self,
        text: &str,
        speed: Option<f64>,
        voice: Option<&str>,
    ) -> Result<(Speech, Option<&'static str>), SpeechError> {
        if text.trim().is_empty() {
            return Err(SpeechError::Empty);
        }
        let mut last: Option<SpeechError> = None;
        let mut primary_error = None;
        for provider in &self.providers {
            match provider.speak_voiced(text, speed, voice).await {
                Ok((spoken, error)) => return Ok((spoken, primary_error.or(error))),
                Err(SpeechError::Empty) => return Err(SpeechError::Empty),
                Err(error) => {
                    primary_error.get_or_insert(error.code());
                    last = Some(error);
                }
            }
        }
        Err(last.expect("a chain has a provider"))
    }

    async fn probe_stream(&self, text: &str) -> Result<SpeechStream, SpeechError> {
        self.providers[0].probe_stream(text).await
    }

    async fn speak_stream_voiced(
        &self,
        text: &str,
        speed: Option<f64>,
        selection: Option<&str>,
        voice: Option<&str>,
    ) -> Result<SpeechStream, SpeechError> {
        if text.trim().is_empty() {
            return Err(SpeechError::Empty);
        }
        let mut last: Option<SpeechError> = None;
        for provider in &self.providers {
            match provider
                .speak_stream_voiced(text, speed, selection, voice)
                .await
            {
                Ok(mut stream) => {
                    // Name the voice that is about to speak this block.
                    if stream.voice.is_none() {
                        stream.voice = Some(provider.describe().label);
                    }
                    return Ok(stream);
                }
                Err(SpeechError::Empty) => return Err(SpeechError::Empty),
                Err(error) => last = Some(error),
            }
        }
        Err(last.expect("a chain has a provider"))
    }

    fn forget_held(&self) {
        for provider in &self.providers {
            provider.forget_held();
        }
    }

    async fn voices(&self) -> Result<Vec<VoiceInfo>, SpeechError> {
        Ok(self.catalogue().await?.voices)
    }

    async fn catalogue(&self) -> Result<Catalogue, SpeechError> {
        // The first catalogue wins: that is the voice the reader will
        // most likely hear, and its names are the ones a pick must use.
        let mut last: Option<SpeechError> = None;
        for provider in &self.providers {
            match provider.catalogue().await {
                Ok(listed) if !listed.voices.is_empty() => return Ok(listed),
                Ok(_) => {}
                Err(error) => last = Some(error),
            }
        }
        match last {
            Some(error) => Err(error),
            None => Ok(Catalogue::default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speech::{Description, Pacing, Playback, DEVICE_PACING};
    use std::sync::Mutex;

    struct Stub {
        label: &'static str,
        pacing: Option<Pacing>,
        result: Mutex<Option<Result<Speech, SpeechError>>>,
        calls: Mutex<usize>,
    }

    impl Stub {
        fn ok(label: &'static str) -> Arc<Self> {
            Arc::new(Self {
                label,
                pacing: Some(DEVICE_PACING),
                result: Mutex::new(Some(Ok(Speech {
                    audio: vec![1],
                    content_type: "audio/wav".to_owned(),
                }))),
                calls: Mutex::new(0),
            })
        }
        fn fails(label: &'static str, error: SpeechError) -> Arc<Self> {
            Arc::new(Self {
                label,
                pacing: Some(DEVICE_PACING),
                result: Mutex::new(Some(Err(error))),
                calls: Mutex::new(0),
            })
        }
        fn calls(&self) -> usize {
            *self.calls.lock().expect("calls")
        }
    }

    #[async_trait]
    impl SpeechProvider for Stub {
        fn describe(&self) -> Description {
            Description {
                backend: "stub",
                label: self.label.to_owned(),
                playback: Playback::Audio,
                local_only: false,
                pacing: self.pacing,
                chain: Vec::new(),
            }
        }

        async fn speak(&self, _text: &str, _speed: Option<f64>) -> Result<Speech, SpeechError> {
            *self.calls.lock().expect("calls") += 1;
            self.result
                .lock()
                .expect("result")
                .take()
                .expect("one result per stub")
        }
    }

    fn backend_error(code: &'static str) -> SpeechError {
        SpeechError::Backend {
            code,
            detail: format!("{code} happened"),
        }
    }

    /// Any voice of the chain may be the one that speaks, so only what all of them can say is offered.
    #[test]
    fn a_chain_offers_the_paces_its_voices_share() {
        let paced = |pacing| -> Arc<dyn SpeechProvider> {
            Arc::new(Stub {
                label: "Voice",
                pacing,
                result: Mutex::new(None),
                calls: Mutex::new(0),
            })
        };
        let wide = Some(Pacing::percent(50, 200));
        let narrow = Some(Pacing::percent(70, 120));
        for (voices, offered) in [
            (vec![wide, narrow], narrow),
            (vec![narrow, wide], narrow),
            (vec![wide, None], wide),
            (vec![None, wide], None),
        ] {
            let chain = ChainSpeech::new(voices.iter().copied().map(paced).collect());
            assert_eq!(chain.describe().pacing, offered, "{voices:?}");
        }
    }

    #[tokio::test]
    async fn an_error_falls_through_to_the_next_voice() {
        let first = Stub::fails("First", backend_error("local_tts_unreachable"));
        let second = Stub::ok("Second");
        let chain = ChainSpeech::new(vec![first.clone(), second.clone()]);
        chain.speak("hello", None).await.expect("second speaks");
        assert_eq!(first.calls(), 1);
        assert_eq!(second.calls(), 1);
        assert_eq!(chain.describe().chain, vec!["First", "Second"]);
    }

    #[tokio::test]
    async fn silence_falls_through_like_any_other_refusal() {
        let first = Stub::fails("First", backend_error("wit_silent_audio"));
        let second = Stub::ok("Second");
        let chain = ChainSpeech::new(vec![first, second]);
        chain.speak("hello", None).await.expect("second speaks");
    }

    #[tokio::test]
    async fn when_every_voice_fails_the_last_error_is_the_answer() {
        let chain = ChainSpeech::new(vec![
            Stub::fails("First", backend_error("local_tts_unreachable")),
            Stub::fails("Second", backend_error("wit_rate_limited")),
        ]);
        let error = chain.speak("hello", None).await.expect_err("all failed");
        assert_eq!(error.code(), "wit_rate_limited");
    }

    #[tokio::test]
    async fn empty_text_never_reaches_a_provider() {
        let first = Stub::ok("First");
        let chain = ChainSpeech::new(vec![first.clone()]);
        let error = chain.speak("   ", None).await.expect_err("empty");
        assert_eq!(error.code(), "nothing_to_read");
        assert_eq!(first.calls(), 0);
    }

    #[tokio::test]
    async fn the_stream_names_the_voice_that_spoke() {
        let first = Stub::fails("First", backend_error("local_tts_error"));
        let second = Stub::ok("Second voice");
        let chain = ChainSpeech::new(vec![first, second]);
        let stream = chain
            .speak_stream_voiced("hello", None, None, None)
            .await
            .expect("stream");
        assert_eq!(stream.voice.as_deref(), Some("Second voice"));
    }
}
