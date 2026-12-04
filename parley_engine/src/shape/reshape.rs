// Copyright 2026 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Shaping part of a run on its own, as a browser does with the pieces of a word that a line break
//! splits.

use alloc::vec::Vec;
use core::ops::Range;

use super::shaped_text::ShapedText;
use super::shaper::script_to_harfrust;

/// Shapes some of a [`ShapedText`]'s clusters again, on their own, to measure them as Chromium's
/// line breaker does when it splits a word where shaping isn't safe to break (`ShapingLineBreaker`):
/// the piece ending the line and the piece starting the next are each shaped alone, so kerning and
/// contextual alternates across the split no longer apply.
///
/// Keeps the fonts and shape plans it makes, for the [`ShapedText`] it's used with.
#[derive(Default)]
pub struct Reshaper {
    /// Per run index of the [`ShapedText`]: its font instance, shape plan and units per em.
    runs: Vec<(usize, harfrust::Font, harfrust::ShapePlan, f32)>,
    features: Vec<harfrust::Feature>,
    buffer: Option<harfrust::Buffer>,
}

impl core::fmt::Debug for Reshaper {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Reshaper").finish_non_exhaustive()
    }
}

impl Reshaper {
    /// The index of the run holding shaped cluster `cluster`, if any.
    pub fn run_of(text: &ShapedText, cluster: u32) -> Option<usize> {
        let runs = text.runs();
        let i = runs.partition_point(|r| r.shaped_clusters_range.end <= cluster);
        (i < runs.len() && runs[i].shaped_clusters_range.contains(&cluster)).then_some(i)
    }

    /// How much wider `clusters` (shaped clusters of one run) are shaped on their own than in the
    /// run: their advances then, less their advances now. Zero when they can't be shaped again.
    pub fn delta(&mut self, text: &ShapedText, clusters: Range<u32>) -> f32 {
        if clusters.is_empty() {
            return 0.0;
        }
        let Some(run_index) = Self::run_of(text, clusters.start) else {
            return 0.0;
        };
        let run = &text.runs()[run_index];
        if clusters.end > run.shaped_clusters_range.end || text.text().is_empty() {
            return 0.0;
        }
        let shaped = &text.shaped_clusters()[clusters.start as usize..clusters.end as usize];
        let now: f32 = shaped.iter().map(|c| c.advance).sum();
        let characters = text.characters();
        let first = shaped[0].chars_range.0 as usize;
        let last = shaped[shaped.len() - 1].chars_range.1 as usize;
        let byte_start = characters[first].text_byte_start as usize;
        let byte_end = characters
            .get(last)
            .map_or(run.range.byte_range.end, |c| c.text_byte_start as usize)
            .min(run.range.byte_range.end);
        let source = text.text();
        let Some(piece) = source.get(byte_start..byte_end) else {
            return 0.0;
        };

        let direction = if run.bidi_level.is_rtl() {
            harfrust::Direction::RightToLeft
        } else {
            harfrust::Direction::LeftToRight
        };
        let script = script_to_harfrust(run.script);
        let language = run
            .language
            .as_ref()
            .and_then(|lang| lang.as_str().parse::<harfrust::Language>().ok());
        self.features.clear();
        self.features
            .extend(text.features()[run.features_range.clone()].iter().map(|f| {
                harfrust::Feature::new(harfrust::Tag::new(&f.tag.to_bytes()), f.value as u32, ..)
            }));

        let slot = match self.runs.iter().position(|(i, ..)| *i == run_index) {
            Some(slot) => slot,
            None => {
                let font = &text.fonts()[run.font_index];
                let (data, _) = font.font.data.clone().into_raw_parts();
                let Some(base) = harfrust::Font::new(data, font.font.index) else {
                    return 0.0;
                };
                let coords: Vec<harfrust::font::NormalizedCoord> = text.normalized_coords()
                    [run.normalized_coords_range.clone()]
                .iter()
                .map(|c| harfrust::font::NormalizedCoord::from_bits(c.to_bits()))
                .collect();
                let instance = base
                    .instance_builder()
                    .normalized_coords(coords.iter().copied())
                    .build();
                let plan = harfrust::ShapePlan::new(
                    &instance,
                    direction,
                    Some(script),
                    language.as_ref(),
                    &self.features,
                );
                let Ok(font_ref) =
                    skrifa::FontRef::from_index(font.font.data.as_ref(), font.font.index)
                else {
                    return 0.0;
                };
                let upem = skrifa::metrics::Metrics::new(
                    &font_ref,
                    skrifa::prelude::Size::unscaled(),
                    coords.as_slice(),
                )
                .units_per_em as f32;
                self.runs.push((run_index, instance, plan, upem));
                self.runs.len() - 1
            }
        };
        let (_, instance, plan, upem) = &self.runs[slot];

        let mut buffer = self.buffer.take().unwrap_or_default();
        buffer.clear();
        buffer.set_cluster_level(harfrust::ClusterLevel::MonotoneCharacters);
        #[expect(clippy::cast_possible_truncation, reason = "a piece of one run")]
        for (i, ch) in piece.chars().enumerate() {
            buffer.push(ch.into(), i as u32);
        }
        // As Chromium's reshaping does: the text around the piece is context, not shaped.
        buffer.set_pre_context(&source[..byte_start]);
        buffer.set_post_context(&source[byte_end..]);
        buffer.set_direction(direction);
        buffer.set_script(Some(script));
        buffer.set_language(language);
        let shaped = harfrust::shape(
            &harfrust::ShaperFont::new(instance),
            &mut buffer,
            harfrust::ShapeOptions::new()
                .plan(Some(plan))
                .features(&self.features)
                .point_size(Some(run.font_size)),
        );
        let alone = shaped.is_ok().then(|| {
            buffer
                .glyph_positions()
                .iter()
                .map(|p| p.x_advance as f32)
                .sum::<f32>()
                * run.font_size
                / upem
        });
        self.buffer = Some(buffer);
        alone.map_or(0.0, |alone| alone - now)
    }
}
