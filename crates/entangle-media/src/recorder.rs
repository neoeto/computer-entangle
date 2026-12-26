//! Zero-reencode pure-Rust ISO-BMFF (`.mp4`) session video recorder.
//!
//! Directly muxes incoming Annex-B H.264 (`avc1`/`avcC`) or H.265 (`hvc1`/`hvcC`) packets
//! received over QUIC into a standard `.mp4` file playable in QuickTime, Windows Media Player,
//! and VLC with ~0% extra CPU encoding overhead.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use entangle_proto::VideoCodecKind;

use crate::MediaError;

const TIMESCALE: u32 = 90_000;
const DEFAULT_FRAME_DUR_TICKS: u32 = TIMESCALE / 30;

struct SampleEntry {
    size: u32,
    offset: u64,
    duration_ticks: u32,
    is_keyframe: bool,
}

/// Live `.mp4` file muxer accepting Annex-B H.264 / H.265 encoded packets.
pub struct Mp4VideoRecorder {
    path: PathBuf,
    writer: BufWriter<File>,
    codec: Option<VideoCodecKind>,
    width: u32,
    height: u32,
    mdat_header_pos: u64,
    mdat_data_start: u64,
    bytes_written_in_mdat: u64,
    // Codec parameter sets captured from Annex-B stream
    h264_sps: Option<Vec<u8>>,
    h264_pps: Option<Vec<u8>>,
    hevc_vps: Option<Vec<u8>>,
    hevc_sps: Option<Vec<u8>>,
    hevc_pps: Option<Vec<u8>>,
    first_pts_us: Option<u64>,
    last_pts_us: Option<u64>,
    samples: Vec<SampleEntry>,
    finalized: bool,
}

impl Mp4VideoRecorder {
    /// Open a new `.mp4` file for zero-reencode recording.
    pub fn create(path: PathBuf) -> Result<Self, MediaError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| MediaError::Codec(format!("create recording dir failed: {e}")))?;
        }
        let file = File::create(&path)
            .map_err(|e| MediaError::Codec(format!("create mp4 file failed: {e}")))?;
        let mut writer = BufWriter::with_capacity(256 * 1024, file);

        // 1. Write `ftyp` box (isom / iso2 / avc1 / mp41)
        let mut ftyp = Vec::with_capacity(32);
        ftyp.extend_from_slice(b"isom");
        ftyp.extend_from_slice(&0x0000_0200u32.to_be_bytes());
        ftyp.extend_from_slice(b"isom");
        ftyp.extend_from_slice(b"iso2");
        ftyp.extend_from_slice(b"avc1");
        ftyp.extend_from_slice(b"mp41");
        write_box(&mut writer, *b"ftyp", &ftyp)?;

        // 2. Reserve 16-byte extended-size `mdat` header (supports files > 4 GiB cleanly)
        let mdat_header_pos = writer
            .stream_position()
            .map_err(|e| MediaError::Codec(e.to_string()))?;
        writer
            .write_all(&1u32.to_be_bytes())
            .map_err(|e| MediaError::Codec(e.to_string()))?;
        writer
            .write_all(b"mdat")
            .map_err(|e| MediaError::Codec(e.to_string()))?;
        writer
            .write_all(&16u64.to_be_bytes())
            .map_err(|e| MediaError::Codec(e.to_string()))?;
        let mdat_data_start = mdat_header_pos + 16;

        Ok(Self {
            path,
            writer,
            codec: None,
            width: 0,
            height: 0,
            mdat_header_pos,
            mdat_data_start,
            bytes_written_in_mdat: 0,
            h264_sps: None,
            h264_pps: None,
            hevc_vps: None,
            hevc_sps: None,
            hevc_pps: None,
            first_pts_us: None,
            last_pts_us: None,
            samples: Vec::new(),
            finalized: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn frame_count(&self) -> usize {
        self.samples.len()
    }

    /// Append one incoming Annex-B H.264 or H.265 packet.
    /// Automatically waits for the first keyframe + parameter sets before writing samples,
    /// and ignores interleaved `LosslessRgba` still-frame refinement packets.
    pub fn write_packet(
        &mut self,
        codec: VideoCodecKind,
        width: u32,
        height: u32,
        pts_us: u64,
        is_keyframe: bool,
        annex_b: &[u8],
    ) -> Result<(), MediaError> {
        if self.finalized || annex_b.is_empty() {
            return Ok(());
        }
        if !matches!(codec, VideoCodecKind::H264 | VideoCodecKind::H265) {
            return Ok(());
        }
        // Lock recorder to the first compressed codec encountered
        if let Some(existing) = self.codec {
            if existing != codec {
                return Ok(());
            }
        } else {
            self.codec = Some(codec);
        }

        let nals = split_annex_b_nals(annex_b);
        if nals.is_empty() {
            return Ok(());
        }

        let mut vcl_nals: Vec<&[u8]> = Vec::with_capacity(nals.len());
        let mut nal_is_idr = is_keyframe;

        for nal in nals {
            if nal.is_empty() {
                continue;
            }
            match codec {
                VideoCodecKind::H264 => {
                    let nal_type = nal[0] & 0x1F;
                    match nal_type {
                        7 => self.h264_sps = Some(nal.to_vec()),
                        8 => self.h264_pps = Some(nal.to_vec()),
                        5 => {
                            nal_is_idr = true;
                            vcl_nals.push(nal);
                        }
                        9 => {} // AUD
                        _ => vcl_nals.push(nal),
                    }
                }
                VideoCodecKind::H265 => {
                    let nal_type = (nal[0] >> 1) & 0x3F;
                    match nal_type {
                        32 => self.hevc_vps = Some(nal.to_vec()),
                        33 => self.hevc_sps = Some(nal.to_vec()),
                        34 => self.hevc_pps = Some(nal.to_vec()),
                        19..=21 => {
                            nal_is_idr = true;
                            vcl_nals.push(nal);
                        }
                        35 => {} // AUD
                        _ => vcl_nals.push(nal),
                    }
                }
                _ => {}
            }
        }

        if vcl_nals.is_empty() {
            return Ok(());
        }

        // Wait for the first keyframe + parameter sets so the MP4 opens cleanly at t=0
        let has_params = match codec {
            VideoCodecKind::H264 => self.h264_sps.is_some() && self.h264_pps.is_some(),
            VideoCodecKind::H265 => {
                self.hevc_vps.is_some() && self.hevc_sps.is_some() && self.hevc_pps.is_some()
            }
            _ => false,
        };
        if self.samples.is_empty() && (!nal_is_idr || !has_params) {
            return Ok(());
        }

        if self.width == 0 || self.height == 0 {
            self.width = width.max(16);
            self.height = height.max(16);
        }

        // Update previous sample's exact duration using PTS delta
        if let Some(prev_pts) = self.last_pts_us {
            let delta_us = pts_us.saturating_sub(prev_pts).clamp(5_000, 1_000_000);
            let ticks = ((delta_us as u128 * TIMESCALE as u128) / 1_000_000) as u32;
            if let Some(prev_sample) = self.samples.last_mut() {
                prev_sample.duration_ticks = ticks.max(1);
            }
        } else {
            self.first_pts_us = Some(pts_us);
        }
        self.last_pts_us = Some(pts_us);

        let sample_offset = self.mdat_data_start + self.bytes_written_in_mdat;
        let mut sample_size = 0u32;
        for nal in vcl_nals {
            let len_u32 = nal.len() as u32;
            self.writer
                .write_all(&len_u32.to_be_bytes())
                .map_err(|e| MediaError::Codec(e.to_string()))?;
            self.writer
                .write_all(nal)
                .map_err(|e| MediaError::Codec(e.to_string()))?;
            sample_size = sample_size.saturating_add(4 + len_u32);
        }

        self.bytes_written_in_mdat += sample_size as u64;
        self.samples.push(SampleEntry {
            size: sample_size,
            offset: sample_offset,
            duration_ticks: DEFAULT_FRAME_DUR_TICKS,
            is_keyframe: nal_is_idr,
        });
        Ok(())
    }

    /// Patch `mdat` size, append the `moov` index atom, and flush the `.mp4` file cleanly.
    pub fn finish(&mut self) -> Result<usize, MediaError> {
        if self.finalized {
            return Ok(self.samples.len());
        }
        self.finalized = true;

        self.writer
            .flush()
            .map_err(|e| MediaError::Codec(e.to_string()))?;

        let total_mdat_size = 16 + self.bytes_written_in_mdat;
        self.writer
            .seek(SeekFrom::Start(self.mdat_header_pos + 8))
            .map_err(|e| MediaError::Codec(e.to_string()))?;
        self.writer
            .write_all(&total_mdat_size.to_be_bytes())
            .map_err(|e| MediaError::Codec(e.to_string()))?;
        self.writer
            .seek(SeekFrom::End(0))
            .map_err(|e| MediaError::Codec(e.to_string()))?;

        if !self.samples.is_empty()
            && let Some(codec) = self.codec
        {
            let moov = self.build_moov(codec);
            write_box(&mut self.writer, *b"moov", &moov)?;
        }

        self.writer
            .flush()
            .map_err(|e| MediaError::Codec(e.to_string()))?;
        Ok(self.samples.len())
    }

    fn build_moov(&self, codec: VideoCodecKind) -> Vec<u8> {
        let total_duration: u64 = self.samples.iter().map(|s| s.duration_ticks as u64).sum();
        let dur_u32 = total_duration.min(u32::MAX as u64) as u32;

        // `mvhd` (version 0)
        let mut mvhd = Vec::with_capacity(100);
        mvhd.extend_from_slice(&0u32.to_be_bytes()); // version + flags
        mvhd.extend_from_slice(&0u32.to_be_bytes()); // creation_time
        mvhd.extend_from_slice(&0u32.to_be_bytes()); // modification_time
        mvhd.extend_from_slice(&TIMESCALE.to_be_bytes());
        mvhd.extend_from_slice(&dur_u32.to_be_bytes());
        mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
        mvhd.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
        mvhd.extend_from_slice(&[0u8; 10]); // reserved
        // Identity matrix (3x3 fixed point)
        for val in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
            mvhd.extend_from_slice(&val.to_be_bytes());
        }
        mvhd.extend_from_slice(&[0u8; 24]); // pre_defined
        mvhd.extend_from_slice(&2u32.to_be_bytes()); // next_track_ID

        // `tkhd` (version 0, flags=3 enabled+in_movie)
        let mut tkhd = Vec::with_capacity(84);
        tkhd.extend_from_slice(&0x0000_0003u32.to_be_bytes());
        tkhd.extend_from_slice(&0u32.to_be_bytes()); // creation_time
        tkhd.extend_from_slice(&0u32.to_be_bytes()); // modification_time
        tkhd.extend_from_slice(&1u32.to_be_bytes()); // track_ID
        tkhd.extend_from_slice(&0u32.to_be_bytes()); // reserved
        tkhd.extend_from_slice(&dur_u32.to_be_bytes());
        tkhd.extend_from_slice(&[0u8; 8]); // reserved
        tkhd.extend_from_slice(&0u16.to_be_bytes()); // layer
        tkhd.extend_from_slice(&0u16.to_be_bytes()); // alternate_group
        tkhd.extend_from_slice(&0u16.to_be_bytes()); // volume (video = 0)
        tkhd.extend_from_slice(&0u16.to_be_bytes()); // reserved
        for val in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
            tkhd.extend_from_slice(&val.to_be_bytes());
        }
        tkhd.extend_from_slice(&(self.width << 16).to_be_bytes());
        tkhd.extend_from_slice(&(self.height << 16).to_be_bytes());

        // `mdhd`
        let mut mdhd = Vec::with_capacity(24);
        mdhd.extend_from_slice(&0u32.to_be_bytes());
        mdhd.extend_from_slice(&0u32.to_be_bytes());
        mdhd.extend_from_slice(&0u32.to_be_bytes());
        mdhd.extend_from_slice(&TIMESCALE.to_be_bytes());
        mdhd.extend_from_slice(&dur_u32.to_be_bytes());
        mdhd.extend_from_slice(&0x55C4u16.to_be_bytes()); // 'und' language
        mdhd.extend_from_slice(&0u16.to_be_bytes());

        // `hdlr` (vide)
        let mut hdlr = Vec::with_capacity(48);
        hdlr.extend_from_slice(&0u32.to_be_bytes());
        hdlr.extend_from_slice(&0u32.to_be_bytes());
        hdlr.extend_from_slice(b"vide");
        hdlr.extend_from_slice(&[0u8; 12]);
        hdlr.extend_from_slice(b"Entangle Video\0");

        // `vmhd` (flags = 1)
        let mut vmhd = Vec::with_capacity(12);
        vmhd.extend_from_slice(&1u32.to_be_bytes());
        vmhd.extend_from_slice(&[0u8; 8]);

        // `dinf` -> `dref` -> `url ` (self-contained flag = 1)
        let url_box = make_box(*b"url ", &1u32.to_be_bytes());
        let mut dref_body = Vec::with_capacity(8 + url_box.len());
        dref_body.extend_from_slice(&0u32.to_be_bytes());
        dref_body.extend_from_slice(&1u32.to_be_bytes());
        dref_body.extend_from_slice(&url_box);
        let dinf = make_box(*b"dref", &dref_body);

        // `stsd`
        let sample_entry_box = self.build_visual_sample_entry(codec);
        let mut stsd = Vec::with_capacity(8 + sample_entry_box.len());
        stsd.extend_from_slice(&0u32.to_be_bytes());
        stsd.extend_from_slice(&1u32.to_be_bytes());
        stsd.extend_from_slice(&sample_entry_box);

        // `stts` (run-length encoded sample durations)
        let mut stts_runs: Vec<(u32, u32)> = Vec::new();
        for s in &self.samples {
            if let Some(last) = stts_runs.last_mut()
                && last.1 == s.duration_ticks
            {
                last.0 += 1;
            } else {
                stts_runs.push((1, s.duration_ticks));
            }
        }
        let mut stts = Vec::with_capacity(8 + stts_runs.len() * 8);
        stts.extend_from_slice(&0u32.to_be_bytes());
        stts.extend_from_slice(&(stts_runs.len() as u32).to_be_bytes());
        for (count, delta) in stts_runs {
            stts.extend_from_slice(&count.to_be_bytes());
            stts.extend_from_slice(&delta.to_be_bytes());
        }

        // `stss` (sync / keyframe sample indices, 1-based)
        let sync_indices: Vec<u32> = self
            .samples
            .iter()
            .enumerate()
            .filter(|(_, s)| s.is_keyframe)
            .map(|(i, _)| (i + 1) as u32)
            .collect();
        let mut stss = Vec::with_capacity(8 + sync_indices.len() * 4);
        stss.extend_from_slice(&0u32.to_be_bytes());
        stss.extend_from_slice(&(sync_indices.len() as u32).to_be_bytes());
        for idx in sync_indices {
            stss.extend_from_slice(&idx.to_be_bytes());
        }

        // `stsc` (1 sample per chunk for simplicity and 1:1 co64 mapping)
        let mut stsc = Vec::with_capacity(20);
        stsc.extend_from_slice(&0u32.to_be_bytes());
        stsc.extend_from_slice(&1u32.to_be_bytes());
        stsc.extend_from_slice(&1u32.to_be_bytes()); // first_chunk
        stsc.extend_from_slice(&1u32.to_be_bytes()); // samples_per_chunk
        stsc.extend_from_slice(&1u32.to_be_bytes()); // sample_description_index

        // `stsz`
        let mut stsz = Vec::with_capacity(12 + self.samples.len() * 4);
        stsz.extend_from_slice(&0u32.to_be_bytes());
        stsz.extend_from_slice(&0u32.to_be_bytes()); // variable sizes
        stsz.extend_from_slice(&(self.samples.len() as u32).to_be_bytes());
        for s in &self.samples {
            stsz.extend_from_slice(&s.size.to_be_bytes());
        }

        // `co64` (64-bit chunk offsets, supports recordings > 4 GiB)
        let mut co64 = Vec::with_capacity(8 + self.samples.len() * 8);
        co64.extend_from_slice(&0u32.to_be_bytes());
        co64.extend_from_slice(&(self.samples.len() as u32).to_be_bytes());
        for s in &self.samples {
            co64.extend_from_slice(&s.offset.to_be_bytes());
        }

        let mut stbl = Vec::new();
        stbl.extend_from_slice(&make_box(*b"stsd", &stsd));
        stbl.extend_from_slice(&make_box(*b"stts", &stts));
        stbl.extend_from_slice(&make_box(*b"stss", &stss));
        stbl.extend_from_slice(&make_box(*b"stsc", &stsc));
        stbl.extend_from_slice(&make_box(*b"stsz", &stsz));
        stbl.extend_from_slice(&make_box(*b"co64", &co64));

        let mut minf = Vec::new();
        minf.extend_from_slice(&make_box(*b"vmhd", &vmhd));
        minf.extend_from_slice(&make_box(*b"dinf", &dinf));
        minf.extend_from_slice(&make_box(*b"stbl", &stbl));

        let mut mdia = Vec::new();
        mdia.extend_from_slice(&make_box(*b"mdhd", &mdhd));
        mdia.extend_from_slice(&make_box(*b"hdlr", &hdlr));
        mdia.extend_from_slice(&make_box(*b"minf", &minf));

        let mut trak = Vec::new();
        trak.extend_from_slice(&make_box(*b"tkhd", &tkhd));
        trak.extend_from_slice(&make_box(*b"mdia", &mdia));

        let mut moov = Vec::new();
        moov.extend_from_slice(&make_box(*b"mvhd", &mvhd));
        moov.extend_from_slice(&make_box(*b"trak", &trak));
        moov
    }

    fn build_visual_sample_entry(&self, codec: VideoCodecKind) -> Vec<u8> {
        let mut entry = Vec::with_capacity(128);
        entry.extend_from_slice(&[0u8; 6]); // reserved
        entry.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
        entry.extend_from_slice(&[0u8; 16]); // pre_defined + reserved
        entry.extend_from_slice(&(self.width as u16).to_be_bytes());
        entry.extend_from_slice(&(self.height as u16).to_be_bytes());
        entry.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // horizresolution 72 dpi
        entry.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // vertresolution 72 dpi
        entry.extend_from_slice(&0u32.to_be_bytes()); // reserved
        entry.extend_from_slice(&1u16.to_be_bytes()); // frame_count
        entry.extend_from_slice(&[0u8; 32]); // compressorname
        entry.extend_from_slice(&0x0018u16.to_be_bytes()); // depth 24
        entry.extend_from_slice(&(-1i16).to_be_bytes()); // pre_defined

        match codec {
            VideoCodecKind::H264 => {
                let sps = self.h264_sps.as_deref().unwrap_or(&[]);
                let pps = self.h264_pps.as_deref().unwrap_or(&[]);
                let profile = sps.get(1).copied().unwrap_or(0x4D);
                let compat = sps.get(2).copied().unwrap_or(0x40);
                let level = sps.get(3).copied().unwrap_or(0x28);

                let mut avcc = Vec::with_capacity(16 + sps.len() + pps.len());
                avcc.push(1); // configurationVersion
                avcc.push(profile);
                avcc.push(compat);
                avcc.push(level);
                avcc.push(0xFF); // 4-byte NAL length size
                avcc.push(0xE1); // numOfSequenceParameterSets = 1
                avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
                avcc.extend_from_slice(sps);
                avcc.push(1); // numOfPictureParameterSets = 1
                avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
                avcc.extend_from_slice(pps);

                entry.extend_from_slice(&make_box(*b"avcC", &avcc));
                make_box(*b"avc1", &entry)
            }
            VideoCodecKind::H265 => {
                let vps = self.hevc_vps.as_deref().unwrap_or(&[]);
                let sps = self.hevc_sps.as_deref().unwrap_or(&[]);
                let pps = self.hevc_pps.as_deref().unwrap_or(&[]);

                let mut hvcc = Vec::with_capacity(48 + vps.len() + sps.len() + pps.len());
                hvcc.push(1); // configurationVersion
                hvcc.push(0x01); // general_profile_idc = Main (1)
                hvcc.extend_from_slice(&0x6000_0000u32.to_be_bytes()); // profile_compatibility_flags
                hvcc.extend_from_slice(&[0x90, 0x00, 0x00, 0x00, 0x00, 0x00]); // constraint_indicator_flags
                hvcc.push(120); // general_level_idc (4.0)
                hvcc.extend_from_slice(&0xF000u16.to_be_bytes()); // min_spatial_segmentation_idc
                hvcc.push(0xFC); // parallelismType
                hvcc.push(0xFD); // chromaFormat = 4:2:0
                hvcc.push(0xF8); // bitDepthLumaMinus8 = 0
                hvcc.push(0xF8); // bitDepthChromaMinus8 = 0
                hvcc.extend_from_slice(&0u16.to_be_bytes()); // avgFrameRate
                hvcc.push(0x0F); // constantFrameRate=0, numTemporalLayers=1, temporalIdNested=1, lengthSizeMinusOne=3 (4 bytes)
                hvcc.push(3); // numOfArrays (VPS, SPS, PPS)

                for (nal_type, nal) in [(32u8, vps), (33u8, sps), (34u8, pps)] {
                    hvcc.push(0x80 | nal_type); // array_completeness=1
                    hvcc.extend_from_slice(&1u16.to_be_bytes()); // numNalus = 1
                    hvcc.extend_from_slice(&(nal.len() as u16).to_be_bytes());
                    hvcc.extend_from_slice(nal);
                }

                entry.extend_from_slice(&make_box(*b"hvcC", &hvcc));
                make_box(*b"hvc1", &entry)
            }
            _ => make_box(*b"avc1", &entry),
        }
    }
}

impl Drop for Mp4VideoRecorder {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

fn make_box(fourcc: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&fourcc);
    out.extend_from_slice(payload);
    out
}

fn write_box<W: Write>(writer: &mut W, fourcc: [u8; 4], payload: &[u8]) -> Result<(), MediaError> {
    let bytes = make_box(fourcc, payload);
    writer
        .write_all(&bytes)
        .map_err(|e| MediaError::Codec(e.to_string()))
}

/// Split an Annex-B bitstream (`00 00 01` or `00 00 00 01` start codes) into raw NAL slices.
pub fn split_annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let len = data.len();
    let mut i = 0usize;
    while i + 2 < len {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            } else if i + 3 < len && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }

    let mut nals = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let nal_start = starts[idx].1;
        let nal_end = starts.get(idx + 1).map(|(s, _)| *s).unwrap_or(len);
        if nal_start < nal_end {
            nals.push(&data[nal_start..nal_end]);
        }
    }
    nals
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{MockScreenCapturer, ScreenCapturer};
    use crate::codec::VideoEncoder;
    use crate::codec::openh264_codec::OpenH264Encoder;

    #[test]
    fn muxes_real_openh264_packets_into_valid_mp4_atoms() {
        let dir = tempfile::tempdir().unwrap();
        let mp4_path = dir.path().join("session.mp4");
        let capturer = MockScreenCapturer::new(320, 240);
        let mut enc = OpenH264Encoder::new(2_000, 30).unwrap();

        let mut rec = Mp4VideoRecorder::create(mp4_path.clone()).unwrap();
        for i in 0..5u64 {
            let frame = capturer.capture_frame(1, i * 33_333).unwrap();
            let pkt = enc
                .encode_rgba(&frame.rgba, frame.width, frame.height, i == 0)
                .unwrap();
            rec.write_packet(
                pkt.codec,
                pkt.width,
                pkt.height,
                i * 33_333,
                pkt.is_keyframe,
                &pkt.data,
            )
            .unwrap();
        }
        let written_frames = rec.finish().unwrap();
        assert_eq!(written_frames, 5);

        let bytes = std::fs::read(&mp4_path).unwrap();
        assert_eq!(&bytes[4..8], b"ftyp");
        assert!(bytes.windows(4).any(|w| w == b"mdat"));
        assert!(bytes.windows(4).any(|w| w == b"moov"));
        assert!(bytes.windows(4).any(|w| w == b"avc1"));
        assert!(bytes.windows(4).any(|w| w == b"avcC"));
        assert!(bytes.windows(4).any(|w| w == b"stss"));
    }
}
