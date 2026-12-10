//! Which access units reach the handler after a gap in the video.

use str0m::rtp::Ssrc;

use crate::session::VideoCodec;

/// The H.265 NAL unit types of the random access pictures that RASL pictures may lead, a BLA
/// picture with leading pictures and a CRA picture, and of the two kinds of leading picture
/// (ITU-T H.265 table 7-1).
const H265_BLA_W_LP: u8 = 16;
const H265_CRA: u8 = 21;
const H265_RADL_N: u8 = 6;
const H265_RADL_R: u8 = 7;
const H265_RASL_N: u8 = 8;
const H265_RASL_R: u8 = 9;

/// The H.265 NAL unit types of the video, sequence and picture parameter sets.
const H265_PARAMETER_SETS: [u8; 3] = [32, 33, 34];

/// The most bytes of parameter sets kept while waiting for a key frame. A stream's sets take a
/// few hundred bytes, so a larger pile means the waiting has run long, and the newest sets win.
/// A single set larger than this is not kept.
const MAX_KEPT_PARAMETER_SETS: usize = 16 * 1024;

/// What to do with an access unit.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Admit {
    /// Drop it and ask the sender for a key frame.
    Wait,
    /// Drop it without asking, as a RASL picture that may refer to pictures before the CRA or
    /// BLA picture the video resumed at.
    Skip,
    /// Hand it over.
    Pass,
    /// Hand it over after these parameter sets, in Annex B form, which arrived in access units
    /// that were dropped while waiting for it.
    PassAfter(Vec<u8>),
}

/// Holds the video back after a gap until a key frame whose first slice starts the picture, so
/// every access unit handed over decodes.
///
/// A change of codec or of the RTP stream counts as a gap. In H.265 a CRA picture or a BLA picture
/// with leading pictures ends the wait too, but the RASL pictures among those leading it may refer
/// to pictures before it, so they are dropped until the first picture that does not lead it
/// (ITU-T H.265 sections 7.4.3.2 and 8.1.3). A BLA picture marks a splice in the stream, so its
/// RASL pictures are dropped even without a gap. str0m 0.26 can end an H.265 access unit where a fragmented
/// NAL unit ends, which puts parameter sets in an access unit of their own, so the sets that come
/// while waiting are kept and go out ahead of the key frame.
pub(crate) struct Recovery {
    stream: Option<(VideoCodec, Option<Ssrc>)>,
    waiting: bool,
    skipping_rasl: bool,
    parameter_sets: Vec<u8>,
}

impl Recovery {
    /// A recovery that waits for the first key frame.
    pub(crate) fn new() -> Recovery {
        Recovery {
            stream: None,
            waiting: true,
            skipping_rasl: false,
            parameter_sets: Vec::new(),
        }
    }

    /// Decides on the next access unit, given the RTP stream it came on, whether str0m marks it
    /// as a key frame and whether it follows the previous one without a gap.
    pub(crate) fn admit(
        &mut self,
        codec: VideoCodec,
        source: Option<Ssrc>,
        keyframe: bool,
        contiguous: bool,
        data: &[u8],
    ) -> Admit {
        if self.stream != Some((codec, source)) {
            self.stream = Some((codec, source));
            self.parameter_sets.clear();
            self.waiting = true;
            self.skipping_rasl = false;
        } else if !contiguous {
            self.waiting = true;
            self.skipping_rasl = false;
        }
        if self.waiting {
            if let Some((kind, true)) = keyframe.then(|| first_slice(codec, data)).flatten() {
                self.waiting = false;
                self.skipping_rasl = codec == VideoCodec::H265 && (kind == H265_BLA_W_LP || kind == H265_CRA);
                if self.parameter_sets.is_empty() {
                    return Admit::Pass;
                }
                return Admit::PassAfter(std::mem::take(&mut self.parameter_sets));
            }
            if codec == VideoCodec::H265 {
                self.keep_parameter_sets(data);
            }
            return Admit::Wait;
        }
        if keyframe && codec == VideoCodec::H265 && first_slice(codec, data) == Some((H265_BLA_W_LP, true)) {
            self.skipping_rasl = true;
            return Admit::Pass;
        }
        if self.skipping_rasl {
            match first_slice(codec, data) {
                Some((H265_RASL_N | H265_RASL_R, _)) => return Admit::Skip,
                Some((H265_RADL_N | H265_RADL_R, _)) => {}
                Some((_, true)) => self.skipping_rasl = false,
                _ => {}
            }
        }
        Admit::Pass
    }

    fn keep_parameter_sets(&mut self, data: &[u8]) {
        for nal in nal_units(data) {
            let kind = (nal[0] >> 1) & 0x3f;
            if H265_PARAMETER_SETS.contains(&kind) && nal.len() + 4 <= MAX_KEPT_PARAMETER_SETS {
                if self.parameter_sets.len() + nal.len() + 4 > MAX_KEPT_PARAMETER_SETS {
                    self.parameter_sets.clear();
                }
                self.parameter_sets.extend_from_slice(&[0, 0, 0, 1]);
                self.parameter_sets.extend_from_slice(nal);
            }
        }
    }
}

/// The NAL unit type of an access unit's first slice and whether that slice starts the picture,
/// or `None` when the access unit holds no slice.
///
/// In H.264 a slice is NAL type 1 to 5, and it starts the picture when `first_mb_in_slice`, an
/// Exp-Golomb code, is the single bit 1 for 0 (ITU-T H.264 sections 7.3.3 and 9.1). In H.265 a
/// slice is NAL type 0 to 31, and its header begins with `first_slice_segment_in_pic_flag` after
/// the two-byte NAL unit header (ITU-T H.265 sections 7.3.1.2 and 7.3.6.1).
pub(crate) fn first_slice(codec: VideoCodec, access_unit: &[u8]) -> Option<(u8, bool)> {
    let header_len = match codec {
        VideoCodec::H264 => 1,
        VideoCodec::H265 => 2,
    };
    nal_units(access_unit).find_map(|nal| {
        let (kind, slice) = match codec {
            VideoCodec::H264 => {
                let kind = nal[0] & 0x1f;
                (kind, (1..=5).contains(&kind))
            }
            VideoCodec::H265 => {
                let kind = (nal[0] >> 1) & 0x3f;
                (kind, kind <= 31)
            }
        };
        (slice && nal.len() > header_len).then(|| (kind, nal[header_len] & 0x80 != 0))
    })
}

/// The NAL units of an Annex B access unit, without their start codes and the zero bytes that
/// pad them.
fn nal_units(access_unit: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= access_unit.len() {
        if access_unit[i..i + 3] == [0, 0, 1] {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let ends: Vec<usize> = starts
        .iter()
        .skip(1)
        .map(|start| start - 3)
        .chain([access_unit.len()])
        .collect();
    starts.into_iter().zip(ends).filter_map(move |(start, mut end)| {
        while end > start && access_unit[end - 1] == 0 {
            end -= 1;
        }
        (end > start).then(|| &access_unit[start..end])
    })
}

#[cfg(test)]
mod tests {
    use str0m::rtp::Ssrc;

    use super::{Admit, MAX_KEPT_PARAMETER_SETS, Recovery, first_slice};
    use crate::session::VideoCodec;

    const H264_IDR: [u8; 19] = [
        0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 0, 1, 0x68, 0xce, 0, 0, 0, 1, 0x65, 0x88,
    ];
    const H264_IDR_TAIL: [u8; 7] = [0, 0, 0, 1, 0x65, 0x41, 0x9a];
    const H264_P: [u8; 7] = [0, 0, 0, 1, 0x41, 0x9a, 0x02];

    const H265_SETS: [u8; 18] = [0, 0, 0, 1, 0x40, 0x01, 0x0c, 0, 0, 0, 1, 0x42, 0x01, 0x01, 0, 0, 0, 1];
    const H265_IDR: [u8; 8] = [0, 0, 0, 1, 0x26, 0x01, 0xaf, 0x09];
    const H265_IDR_TAIL: [u8; 8] = [0, 0, 0, 1, 0x26, 0x01, 0x2f, 0x09];
    const H265_CRA: [u8; 8] = [0, 0, 0, 1, 0x2a, 0x01, 0xaf, 0x09];
    const H265_BLA_W_LP: [u8; 8] = [0, 0, 0, 1, 0x20, 0x01, 0xaf, 0x09];
    const H265_CRA_TAIL: [u8; 8] = [0, 0, 0, 1, 0x2a, 0x01, 0x2f, 0x09];
    const H265_RASL: [u8; 8] = [0, 0, 0, 1, 0x10, 0x01, 0xaf, 0x09];
    const H265_RADL: [u8; 8] = [0, 0, 0, 1, 0x0e, 0x01, 0xaf, 0x09];
    const H265_TRAIL: [u8; 8] = [0, 0, 0, 1, 0x02, 0x01, 0xd0, 0x09];

    #[test]
    fn the_first_slice_says_whether_it_starts_the_picture() {
        assert_eq!(first_slice(VideoCodec::H264, &H264_IDR), Some((5, true)));
        assert_eq!(first_slice(VideoCodec::H264, &H264_IDR_TAIL), Some((5, false)));
        assert_eq!(first_slice(VideoCodec::H265, &H265_IDR), Some((19, true)));
        assert_eq!(first_slice(VideoCodec::H265, &H265_IDR_TAIL), Some((19, false)));
        assert_eq!(first_slice(VideoCodec::H265, &H265_SETS), None);
    }

    #[test]
    fn video_resumes_at_a_key_frame_that_starts_its_picture() {
        let mut recovery = Recovery::new();
        assert_eq!(
            recovery.admit(VideoCodec::H264, None, false, true, &H264_P),
            Admit::Wait
        );
        assert_eq!(
            recovery.admit(VideoCodec::H264, None, true, true, &H264_IDR_TAIL),
            Admit::Wait
        );
        assert_eq!(
            recovery.admit(VideoCodec::H264, None, true, true, &H264_IDR),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H264, None, false, true, &H264_P),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H264, None, false, false, &H264_P),
            Admit::Wait
        );
    }

    #[test]
    fn parameter_sets_that_came_alone_go_out_ahead_of_the_key_frame() {
        let mut recovery = Recovery::new();
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_SETS),
            Admit::Wait
        );
        let Admit::PassAfter(sets) = recovery.admit(VideoCodec::H265, None, true, true, &H265_IDR) else {
            panic!("the key frame passes after the sets");
        };
        assert_eq!(sets, [0, 0, 0, 1, 0x40, 0x01, 0x0c, 0, 0, 0, 1, 0x42, 0x01, 0x01]);
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, true, true, &H265_IDR),
            Admit::Pass
        );
    }

    #[test]
    fn rasl_pictures_are_skipped_until_a_picture_that_does_not_lead() {
        let mut recovery = Recovery::new();
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, true, true, &H265_CRA),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, true, true, &H265_CRA_TAIL),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_RASL),
            Admit::Skip
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_RADL),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_RASL),
            Admit::Skip
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_TRAIL),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_RASL),
            Admit::Pass
        );

        let mut recovery = Recovery::new();
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, true, true, &H265_BLA_W_LP),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_RASL),
            Admit::Skip
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_TRAIL),
            Admit::Pass
        );

        let mut recovery = Recovery::new();
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, true, true, &H265_IDR),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_RASL),
            Admit::Pass
        );
    }

    #[test]
    fn a_new_rtp_stream_waits_for_a_key_frame() {
        let (first, second) = (Some(Ssrc::from(1)), Some(Ssrc::from(2)));
        let mut recovery = Recovery::new();
        assert_eq!(
            recovery.admit(VideoCodec::H265, first, true, true, &H265_IDR),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, second, true, true, &H265_CRA),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, second, false, true, &H265_RASL),
            Admit::Skip
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, first, false, true, &H265_TRAIL),
            Admit::Wait
        );
    }

    #[test]
    fn a_bla_picture_drops_its_rasl_pictures_without_a_gap() {
        let mut recovery = Recovery::new();
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, true, true, &H265_IDR),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_TRAIL),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, true, true, &H265_CRA),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_RASL),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, true, true, &H265_BLA_W_LP),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_RASL),
            Admit::Skip
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_TRAIL),
            Admit::Pass
        );
    }

    #[test]
    fn a_change_of_codec_waits_for_a_key_frame_of_the_new_one() {
        let mut recovery = Recovery::new();
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_SETS),
            Admit::Wait
        );
        assert_eq!(
            recovery.admit(VideoCodec::H264, None, true, true, &H264_IDR),
            Admit::Pass
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, false, true, &H265_TRAIL),
            Admit::Wait
        );
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, true, true, &H265_IDR),
            Admit::Pass
        );
    }

    #[test]
    fn a_parameter_set_too_large_to_keep_is_dropped() {
        let mut huge = vec![0, 0, 0, 1, 0x42, 0x01];
        huge.resize(MAX_KEPT_PARAMETER_SETS + 1, 0x55);
        let mut recovery = Recovery::new();
        assert_eq!(recovery.admit(VideoCodec::H265, None, false, true, &huge), Admit::Wait);
        assert_eq!(
            recovery.admit(VideoCodec::H265, None, true, true, &H265_IDR),
            Admit::Pass
        );
    }
}
