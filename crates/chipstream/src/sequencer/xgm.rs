//! Incremental XGM v1 playback through the VGM rendering engine.

use std::ops::{Deref, DerefMut};

use soundlog::stream_budget::StreamWorkLimits;
use soundlog::vgm::{VgmCommandGenerator, VgmStream};
use soundlog::xgm::{XgmDocument, XgmParseLimits, XgmPlaybackOptions, XgmVgmGenerator};

use super::factory::ChipFactoryRegistry;
use super::vgm::config::ChipConfiguration;
use super::vgm::{FadeMarker, StreamFactory};
use super::{PlaybackOptions, VgmSequencer, VgmSequencerError};

/// Track, loop, fade, and resource limits for XGM playback.
#[derive(Debug, Clone, Copy)]
pub struct XgmSequencerOptions {
    /// Loop count and fade duration.
    pub playback: PlaybackOptions,
    /// Zero-based track index.
    pub track: usize,
    /// Maximum source time per traversal, including during fade; resets on a loop.
    /// Default: 20 minutes.
    /// `None` disables the limit.
    pub max_duration: Option<std::time::Duration>,
    /// Source-command work budget, replenished by elapsed playback time.
    pub work_limits: Option<StreamWorkLimits>,
}

impl Default for XgmSequencerOptions {
    fn default() -> Self {
        let defaults = XgmPlaybackOptions::default();
        Self {
            playback: PlaybackOptions::default(),
            track: defaults.track,
            max_duration: defaults.max_duration,
            work_limits: defaults.work_limits,
        }
    }
}

impl From<XgmSequencerOptions> for XgmPlaybackOptions {
    fn from(options: XgmSequencerOptions) -> Self {
        Self {
            track: options.track,
            loop_count: options.playback.loop_count,
            max_duration: options.max_duration,
            work_limits: options.work_limits,
        }
    }
}

pub(super) fn xgm_generator(
    document: XgmDocument,
    options: XgmPlaybackOptions,
    mark_loop: bool,
) -> Result<(Box<dyn VgmCommandGenerator>, Option<FadeMarker>), soundlog::ParseError> {
    if mark_loop {
        let (generator, marker) = XgmVgmGenerator::new_with_loop_marker(document, options)?;
        Ok((Box::new(generator), Some(FadeMarker::Xgm(marker))))
    } else {
        Ok((Box::new(XgmVgmGenerator::new(document, options)?), None))
    }
}

/// A device-independent XGM player producing stereo PCM blocks.
///
/// Playback and PCM mixing follow soundlog's XGM generator. A finite loop
/// count with a nonzero fade continues from the loop boundary while fading.
/// `max_duration` limits each traversal and resets at a loop boundary.
/// Rendering and checkpoint restoration may allocate and are not real-time safe.
/// The underlying [`VgmSequencer`] methods are available through dereferencing.
/// The command-stream sample position does not reset at XGM loop boundaries.
pub struct XgmSequencer<'a> {
    player: VgmSequencer<'a>,
}

impl<'a> Deref for XgmSequencer<'a> {
    type Target = VgmSequencer<'a>;

    fn deref(&self) -> &Self::Target {
        &self.player
    }
}

impl DerefMut for XgmSequencer<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.player
    }
}

impl<'a> XgmSequencer<'a> {
    /// Parse an owned XGM buffer and create a player with the specified options.
    pub fn from_xgm(
        xgm: Vec<u8>,
        output_rate: u32,
        chunk_frames: usize,
        options: XgmSequencerOptions,
    ) -> Result<Self, VgmSequencerError> {
        Self::from_xgm_with_factories(
            xgm,
            output_rate,
            chunk_frames,
            options,
            ChipFactoryRegistry::new(),
        )
    }

    /// Parse an owned XGM buffer and create a player with selected chip factories.
    pub fn from_xgm_with_factories(
        xgm: Vec<u8>,
        output_rate: u32,
        chunk_frames: usize,
        options: XgmSequencerOptions,
        factories: ChipFactoryRegistry,
    ) -> Result<Self, VgmSequencerError> {
        let document = XgmDocument::parse_with_limits(
            &xgm,
            XgmParseLimits {
                max_commands: options.playback.max_document_commands,
                ..Default::default()
            },
        )
        .map_err(VgmSequencerError::Parse)?;
        Self::new_with_factories(document, output_rate, chunk_frames, options, factories)
    }

    /// Create a player from a parsed document.
    pub fn new(
        document: XgmDocument,
        output_rate: u32,
        chunk_frames: usize,
        options: XgmSequencerOptions,
    ) -> Result<Self, VgmSequencerError> {
        Self::new_with_factories(
            document,
            output_rate,
            chunk_frames,
            options,
            ChipFactoryRegistry::new(),
        )
    }

    /// Create a player with selected external chip factories.
    pub fn new_with_factories(
        document: XgmDocument,
        output_rate: u32,
        chunk_frames: usize,
        options: XgmSequencerOptions,
        factories: ChipFactoryRegistry,
    ) -> Result<Self, VgmSequencerError> {
        let fade = super::options::fadeout_samples(options.playback.fadeout)?
            .filter(|samples| *samples != 0);
        let generator_options = options.into();
        let mark_loop = fade.is_some() && options.playback.loop_count.is_some();
        let header = document.header.timing.vgm_header();
        let replay_document = document.clone();
        let (generator, marker) = xgm_generator(document, generator_options, mark_loop)?;
        let stream_factory: StreamFactory = Box::new(move || {
            let (generator, marker) =
                xgm_generator(replay_document.clone(), generator_options, mark_loop)?;
            Ok((VgmStream::from_generator(generator), marker))
        });
        let config = ChipConfiguration::from_header(&header, None, true);
        let mut player = VgmSequencer::from_generator_parts(
            generator,
            Some(stream_factory),
            config,
            output_rate,
            chunk_frames,
            factories,
        )?;
        player.configure_fadeout(fade, marker)?;
        Ok(Self { player })
    }
}
