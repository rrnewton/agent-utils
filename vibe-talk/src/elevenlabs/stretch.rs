//! Faster or slower speech at the same pitch, for a pace the vendor refuses.
//!
//! ElevenLabs answers HTTP 400 to a `speed` outside 0.7 to 1.2, while the reader's Pace runs from
//! 50% to 200%. The vendor is asked for the nearest pace it accepts, and [`Stretch`] makes up the
//! rest on its PCM as it streams, by waveform-similarity overlap-add: short stretches of the voice
//! are laid closer together (or further apart), each joined where it best continues the one before,
//! so words come faster and the voice keeps its pitch.

/// The slowest `speed` ElevenLabs accepts.
pub const VENDOR_MIN_SPEED: f64 = 0.7;
/// The fastest `speed` ElevenLabs accepts.
pub const VENDOR_MAX_SPEED: f64 = 1.2;

/// The paces read-aloud can be delivered at with [`Stretch`] making up what the vendor refuses.
/// Measured, not guessed: see the table under "Reading pace" in the guide.
pub const PACING: crate::speech::Pacing =
    crate::speech::Pacing::percent(50, 200).sped_up_above(120);

/// `speed` as the vendor accepts it.
#[must_use]
pub fn vendor_speed(speed: f64) -> f64 {
    speed.clamp(VENDOR_MIN_SPEED, VENDOR_MAX_SPEED)
}

/// The stretch taken from the voice at a time: 40 ms at 24 kHz.
const SEQUENCE: usize = 960;
/// How far the next one may move to join well: 15 ms, a period of the lowest voice.
const SEEK: usize = 360;
/// How long two of them are blended: 8 ms.
const OVERLAP: usize = 192;

/// Streams 16-bit little-endian mono PCM at 24 kHz, `rate` times as fast.
#[derive(Debug)]
pub struct Stretch {
    rate: f64,
    /// Samples not used yet.
    input: Vec<i16>,
    /// The end of the last stretch, still to be blended into the next.
    tail: Vec<i16>,
    /// The part of a sample the last step could not take.
    owed: f64,
    /// The first byte of a sample a chunk boundary split.
    half: Option<u8>,
}

impl Stretch {
    /// A stretch by `rate`, or `None` when the pace needs none.
    #[must_use]
    pub fn by(rate: f64) -> Option<Self> {
        (rate.is_finite() && rate > 0.0 && (rate - 1.0).abs() > 0.005).then(|| Self {
            rate,
            input: Vec::new(),
            tail: Vec::new(),
            owed: 0.0,
            half: None,
        })
    }

    /// Take a chunk of PCM and hand back what is ready.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut bytes = bytes.iter().copied();
        if let Some(low) = self.half.take() {
            match bytes.next() {
                Some(high) => self.input.push(i16::from_le_bytes([low, high])),
                None => self.half = Some(low),
            }
        }
        while let Some(low) = bytes.next() {
            match bytes.next() {
                Some(high) => self.input.push(i16::from_le_bytes([low, high])),
                None => self.half = Some(low),
            }
        }
        #[allow(clippy::cast_precision_loss)]
        let step = (SEQUENCE - OVERLAP) as f64 * self.rate;
        let mut out = Vec::new();
        let mut at = 0;
        // Enough for the furthest join, and for the step past it.
        while self.input.len() >= at + (SEEK + SEQUENCE).max(steps(step + 1.0)) {
            let from = at + self.join(&self.input[at..]);
            self.blend(from, &mut out);
            out.extend_from_slice(&self.input[from + OVERLAP..from + SEQUENCE - OVERLAP]);
            self.tail = self.input[from + SEQUENCE - OVERLAP..from + SEQUENCE].to_vec();
            let whole = steps(step + self.owed);
            #[allow(clippy::cast_precision_loss)]
            {
                self.owed += step - whole as f64;
            }
            at += whole;
        }
        self.input.drain(..at);
        bytes_of(&out)
    }

    /// The end of the audio: everything still held, so the last word is never cut.
    pub fn finish(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.input.len() >= OVERLAP {
            self.blend(0, &mut out);
            out.extend_from_slice(&self.input[OVERLAP..]);
        } else {
            out.append(&mut self.tail);
        }
        self.input.clear();
        self.tail.clear();
        bytes_of(&out)
    }

    /// Blend the tail into the samples at `from`, or take them as they are at the start.
    fn blend(&self, from: usize, out: &mut Vec<i16>) {
        let next = &self.input[from..from + OVERLAP];
        if self.tail.is_empty() {
            out.extend_from_slice(next);
            return;
        }
        let length = i32::try_from(OVERLAP).unwrap_or(1);
        for ((old, new), at) in self.tail.iter().zip(next).zip(0..length) {
            let mixed = (i32::from(*old) * (length - at) + i32::from(*new) * at) / length;
            out.push(i16::try_from(mixed).unwrap_or(0));
        }
    }

    /// Where in the first [`SEEK`] samples the tail is continued best: the highest normalised
    /// correlation.
    fn join(&self, input: &[i16]) -> usize {
        if self.tail.is_empty() {
            return 0;
        }
        let mut best = (0, f64::MIN);
        for offset in 0..SEEK {
            let (mut product, mut energy) = (0_i64, 1_i64);
            for (old, new) in self.tail.iter().zip(&input[offset..offset + OVERLAP]) {
                product += i64::from(*old) * i64::from(*new);
                energy += i64::from(*new) * i64::from(*new);
            }
            #[allow(clippy::cast_precision_loss)]
            let score = product as f64 / (energy as f64).sqrt();
            if score > best.1 {
                best = (offset, score);
            }
        }
        best.0
    }
}

/// `samples`, never negative, as a whole count.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn steps(samples: f64) -> usize {
    samples.max(0.0) as usize
}

fn bytes_of(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
mod tests {
    use super::*;

    fn tone(samples: usize, hz: f64) -> Vec<u8> {
        let wave = (0..samples).map(|at| {
            ((at as f64 * hz * std::f64::consts::TAU / 24_000.0).sin() * 12_000.0) as i16
        });
        bytes_of(&wave.collect::<Vec<_>>())
    }

    fn samples(bytes: &[u8]) -> Vec<i16> {
        bytes
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect()
    }

    /// Every pace the page offers comes out as long as it should, at the same pitch, with no
    /// click, however the network cuts the chunks.
    #[test]
    fn a_stretched_voice_is_faster_at_the_same_pitch() {
        for pace in [0.5, 1.5, 2.0] {
            let rate = pace / vendor_speed(pace);
            let mut stretch = Stretch::by(rate).expect("a pace the vendor refuses");
            let input = tone(72_000, 220.0);
            let mut out = Vec::new();
            for chunk in input.chunks(1_357) {
                out.extend(stretch.push(chunk));
            }
            out.extend(stretch.finish());
            assert_eq!(out.len() % 2, 0);
            let out = samples(&out);
            let seconds = out.len() as f64 / 24_000.0;
            assert!((seconds - 3.0 / rate).abs() < 0.08, "{pace}: {seconds}");
            let rising = out.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
            let hz = rising as f64 / seconds;
            assert!((hz - 220.0).abs() < 6.0, "{pace}: {hz} Hz");
            // A 220 Hz tone this loud moves at most 692 a sample.
            let jump = out
                .windows(2)
                .map(|w| (i32::from(w[1]) - i32::from(w[0])).abs())
                .max();
            assert!(jump < Some(1_100), "{pace}: {jump:?}");
        }
    }

    #[test]
    fn a_pace_the_vendor_takes_is_not_stretched_and_a_short_word_survives() {
        assert!(Stretch::by(1.0).is_none());
        assert!((vendor_speed(1.5) - 1.2).abs() < 1e-9);
        // What the page is told is where the stretch really begins.
        assert!((f64::from(PACING.own_max) / 100.0 - VENDOR_MAX_SPEED).abs() < 1e-9);
        assert!((vendor_speed(0.5) - 0.7).abs() < 1e-9);
        let word = tone(500, 220.0);
        let mut stretch = Stretch::by(1.25).expect("stretch");
        let mut out = stretch.push(&word);
        out.extend(stretch.finish());
        assert_eq!(out, word);
    }
}
