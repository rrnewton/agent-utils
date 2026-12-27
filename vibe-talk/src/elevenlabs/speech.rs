//! Adapts the ElevenLabs audio client to the shared read-aloud interface.

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt as _;

use crate::config::ElevenLabsConfig;
use crate::speech::{Description, Playback, Speech, SpeechError, SpeechProvider, SpeechStream};

/// ElevenLabs read-aloud with its configuration held behind the provider boundary.
pub struct ElevenLabsSpeech {
    client: Arc<dyn super::SpeechProvider>,
    config: ElevenLabsConfig,
}

impl ElevenLabsSpeech {
    /// Use the given client's connection pool and the deployment's speech settings.
    #[must_use]
    pub fn new(client: Arc<dyn super::SpeechProvider>, config: ElevenLabsConfig) -> Self {
        Self { client, config }
    }
}

fn shared_error(error: super::SpeechError) -> SpeechError {
    let code = error.code();
    let detail = error.to_string();
    match error {
        super::SpeechError::NotConfigured(_) => SpeechError::NotConfigured { code, detail },
        super::SpeechError::Empty => SpeechError::Empty,
        super::SpeechError::Transport(_)
        | super::SpeechError::Status { .. }
        | super::SpeechError::OutOfCredits => SpeechError::Backend { code, detail },
    }
}

#[async_trait]
impl SpeechProvider for ElevenLabsSpeech {
    fn describe(&self) -> Description {
        Description {
            backend: "elevenlabs",
            label: "ElevenLabs".to_owned(),
            playback: Playback::Audio,
            local_only: false,
            pacing: Some(super::stretch::PACING),
            chain: Vec::new(),
        }
    }

    async fn warm_up(&self) -> Result<(), SpeechError> {
        // The client resolves and caches the selected voice before checking for empty text.
        // This opens the reusable connection without asking ElevenLabs to synthesize anything.
        match self.client.speak(&self.config, "", None).await {
            Ok(_) | Err(super::SpeechError::Empty) => Ok(()),
            Err(error) => Err(shared_error(error)),
        }
    }

    async fn speak(&self, text: &str, speed: Option<f64>) -> Result<Speech, SpeechError> {
        // The MP3 endpoint stops at the vendor's limits. Beyond them the
        // normal streaming path stretches PCM. Finish that same audio for
        // the whole-message endpoint rather than dropping the extra pace.
        if let Some(pace) = super::stretch::PACING.nearest(speed) {
            if !(super::stretch::VENDOR_MIN_SPEED..=super::stretch::VENDOR_MAX_SPEED)
                .contains(&pace)
            {
                let mut stream = self.speak_stream(text, Some(pace)).await?;
                let mut audio = Vec::new();
                while let Some(chunk) = stream.chunks.next().await {
                    audio.extend_from_slice(&chunk?);
                }
                if audio.is_empty() {
                    return Err(SpeechError::Backend {
                        code: "speech_no_audio",
                        detail: "the speech provider returned no audio".to_owned(),
                    });
                }
                if let Some(mut header) = stream.preamble.map(|bytes| bytes.to_vec()) {
                    if header == crate::speech::wav_header(u32::MAX, 24_000) {
                        header = crate::speech::wav_header(
                            u32::try_from(audio.len()).unwrap_or(u32::MAX),
                            24_000,
                        );
                    }
                    header.append(&mut audio);
                    audio = header;
                }
                return Ok(Speech {
                    content_type: stream.content_type,
                    audio,
                });
            }
        }
        self.client
            .speak(&self.config, text, speed)
            .await
            .map_err(shared_error)
    }

    async fn speak_stream(
        &self,
        text: &str,
        speed: Option<f64>,
    ) -> Result<SpeechStream, SpeechError> {
        let stream = self
            .client
            .speak_stream(&self.config, text, speed)
            .await
            .map_err(shared_error)?;
        Ok(SpeechStream {
            content_type: stream.content_type,
            preamble: stream.preamble,
            voice: stream.voice,
            session: stream.session,
            chunks: stream
                .chunks
                .map(|chunk| chunk.map_err(shared_error))
                .boxed(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StreamOnly;

    #[async_trait]
    impl crate::elevenlabs::SpeechProvider for StreamOnly {
        async fn speak(
            &self,
            _: &ElevenLabsConfig,
            _: &str,
            _: Option<f64>,
        ) -> Result<Speech, crate::elevenlabs::SpeechError> {
            panic!("the MP3 route cannot stretch the requested speed")
        }

        async fn speak_stream(
            &self,
            _: &ElevenLabsConfig,
            _: &str,
            speed: Option<f64>,
        ) -> Result<crate::elevenlabs::SpeechStream, crate::elevenlabs::SpeechError> {
            assert!(matches!(speed, Some(0.5 | 1.5)));
            Ok(crate::elevenlabs::SpeechStream {
                content_type: "audio/wav".to_owned(),
                preamble: Some(crate::speech::wav_header(u32::MAX, 24_000).into()),
                voice: None,
                session: None,
                chunks: futures_util::stream::iter([
                    Ok(bytes::Bytes::from_static(&[1, 2])),
                    Ok(bytes::Bytes::from_static(&[3, 4])),
                ])
                .boxed(),
            })
        }
    }

    #[tokio::test]
    async fn a_whole_message_beyond_native_pace_uses_the_stretched_stream() {
        let provider = ElevenLabsSpeech::new(Arc::new(StreamOnly), ElevenLabsConfig::default());
        for speed in [0.5, 1.5] {
            let speech = provider.speak("words", Some(speed)).await.expect("speech");
            assert_eq!(speech.content_type, "audio/wav");
            assert_eq!(speech.audio[..44], crate::speech::wav_header(4, 24_000));
            assert_eq!(&speech.audio[44..], &[1, 2, 3, 4]);
        }
    }
}
