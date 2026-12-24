//! The sound of a video. Windows decodes it and plays it; the picture follows its clock.

use std::{
    collections::VecDeque,
    marker::PhantomData,
    path::Path,
    sync::atomic::{AtomicU32, Ordering},
};

use windows::{
    Win32::{
        Media::{
            Audio::{
                CALLBACK_NULL, HWAVEOUT, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR,
                WHDR_DONE, waveOutClose, waveOutGetPosition, waveOutOpen, waveOutPause,
                waveOutPrepareHeader, waveOutReset, waveOutRestart, waveOutUnprepareHeader,
                waveOutWrite,
            },
            MMTIME,
            MediaFoundation::{
                IMFSample, IMFSourceReader, MF_E_INVALIDSTREAMNUMBER, MF_MT_AUDIO_BITS_PER_SAMPLE,
                MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE,
                MF_MT_SUBTYPE, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_FIRST_AUDIO_STREAM,
                MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
                MF_VERSION, MFAudioFormat_PCM, MFCreateMediaType, MFCreateSourceReaderFromURL,
                MFMediaType_Audio, MFSTARTUP_LITE, MFShutdown, MFStartup,
            },
            TIME_SAMPLES,
        },
        System::{
            Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
            LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        },
    },
    core::{GUID, HSTRING, PROPVARIANT, w},
};

/// Why nothing is heard.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Silence {
    /// The video has no sound of its own.
    None,
    /// It may have sound, but Windows can't read it.
    Unreadable,
    /// There are no speakers or headphones.
    NoSpeakers,
}

const TRACK: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
/// This many seconds are handed over ahead of time, so a slow picture leaves no gaps.
const AHEAD: f64 = 0.35;

/// Windows' media parts, for as long as they are used on this thread.
struct Media(PhantomData<*const ()>);

impl Media {
    fn start() -> Option<Self> {
        unsafe {
            // Editions of Windows without media parts lack these. Using one that is missing
            // would end the program. They stay loaded.
            for part in [w!("mfplat.dll"), w!("mfreadwrite.dll")] {
                LoadLibraryExW(part, None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            }
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
            if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
                CoUninitialize();
                return None;
            }
        }
        Some(Self(PhantomData))
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

/// Reads the sound of a file as stereo samples.
struct Track {
    reader: IMFSourceReader,
    channels: usize,
    rate: u32,
    /// Where the next samples belong, once a jump has landed.
    from: Option<f64>,
    ended: bool,
    // Last, so that it outlives the reader.
    _media: Media,
}

impl Track {
    fn open(path: &Path) -> Result<Self, Silence> {
        let media = Media::start().ok_or(Silence::Unreadable)?;
        let unreadable = |_| Silence::Unreadable;
        unsafe {
            let reader =
                MFCreateSourceReaderFromURL(&HSTRING::from(path), None).map_err(unreadable)?;
            reader
                .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
                .map_err(unreadable)?;
            reader.SetStreamSelection(TRACK, true).map_err(|error| {
                if error.code() == MF_E_INVALIDSTREAMNUMBER {
                    Silence::None
                } else {
                    Silence::Unreadable
                }
            })?;
            let wanted = MFCreateMediaType().map_err(unreadable)?;
            wanted
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .and_then(|()| wanted.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM))
                .and_then(|()| wanted.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16))
                .and_then(|()| reader.SetCurrentMediaType(TRACK, None, &wanted))
                .map_err(unreadable)?;
            let mut track = Self {
                reader,
                channels: 0,
                rate: 0,
                from: Some(0.0),
                ended: false,
                _media: media,
            };
            track.read_format().ok_or(Silence::Unreadable)?;
            Ok(track)
        }
    }

    fn read_format(&mut self) -> Option<()> {
        unsafe {
            let format = self.reader.GetCurrentMediaType(TRACK).ok()?;
            self.channels = format.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).ok()? as usize;
            self.rate = format.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).ok()?;
        }
        (self.channels > 0 && self.rate > 0).then_some(())
    }

    fn seek(&mut self, to: f64) {
        let to = to.max(0.0);
        let ticks = PROPVARIANT::from((to * 1e7) as i64);
        self.ended = unsafe {
            self.reader
                .SetCurrentPosition(&GUID::zeroed(), &ticks)
                .is_err()
        };
        self.from = Some(to);
    }

    /// The next stretch, or nothing at the end.
    fn next(&mut self) -> Option<Vec<i16>> {
        while !self.ended {
            let (mut flags, mut time) = (0, 0);
            let mut sample: Option<IMFSample> = None;
            let read = unsafe {
                self.reader.ReadSample(
                    TRACK,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut time),
                    Some(&mut sample),
                )
            };
            let rate = self.rate;
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                self.read_format();
            }
            // The speakers were opened for the first rate.
            self.ended = read.is_err()
                || flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0
                || self.rate != rate;
            if self.rate != rate {
                return None;
            }
            let Some(sample) = sample else {
                continue;
            };
            let Some(mut sound) = stereo_of(&sample, self.channels) else {
                self.ended = true;
                return None;
            };
            if let Some(from) = self.from {
                // A jump lands a little early, or before the sound starts.
                let gap = ((time as f64 / 1e7 - from) * f64::from(rate)).round() as i64;
                if gap < 0 {
                    let early = (gap.unsigned_abs() as usize * 2).min(sound.len());
                    sound.drain(..early);
                } else {
                    let gap = gap.min(i64::from(rate) * 60) as usize * 2;
                    sound.splice(..0, std::iter::repeat_n(0, gap));
                }
                if sound.is_empty() {
                    continue;
                }
                self.from = None;
            }
            if !sound.is_empty() {
                return Some(sound);
            }
        }
        None
    }
}

fn stereo_of(sample: &IMFSample, channels: usize) -> Option<Vec<i16>> {
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().ok()?;
        let (mut data, mut length) = (std::ptr::null_mut(), 0);
        buffer.Lock(&mut data, None, Some(&mut length)).ok()?;
        let sound: Vec<i16> = if data.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(data, length as usize)
                .as_chunks()
                .0
                .iter()
                .map(|&pair| i16::from_le_bytes(pair))
                .collect()
        };
        let _ = buffer.Unlock();
        Some(stereo(&sound, channels))
    }
}

/// Mixes any number of channels down to left and right.
fn stereo(sound: &[i16], channels: usize) -> Vec<i16> {
    match channels {
        1 => sound.iter().flat_map(|&one| [one, one]).collect(),
        2 => sound.to_vec(),
        _ => sound
            .chunks_exact(channels)
            .flat_map(|all| {
                // Front left, front right, center, bass, then pairs of left and right.
                let mut sides = [f32::from(all[0]), f32::from(all[1])];
                if channels >= 5 {
                    let center = f32::from(all[2]);
                    let pairs = if channels == 5 { 3 } else { 4 };
                    for (side, value) in sides.iter_mut().enumerate() {
                        *value += 0.7 * center;
                        for &more in all[pairs..].iter().skip(side).step_by(2) {
                            *value += 0.7 * f32::from(more);
                        }
                        *value /= 1.7;
                    }
                }
                sides.map(|value| value as i16)
            })
            .collect(),
    }
}

struct Block {
    // Windows writes to the header while it plays.
    header: Box<WAVEHDR>,
    _sound: Vec<i16>,
}

/// The sound of one video, played through the speakers.
pub struct Sound {
    track: Track,
    speakers: HWAVEOUT,
    blocks: VecDeque<Block>,
    start: f64,
    /// Samples handed over since `start`.
    given: u64,
    paused: bool,
}

const HEADER: u32 = size_of::<WAVEHDR>() as u32;

impl Sound {
    pub fn open(path: &Path) -> Result<Self, Silence> {
        let track = Track::open(path)?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: track.rate,
            nAvgBytesPerSec: track.rate * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut speakers = HWAVEOUT::default();
        let answer = unsafe {
            waveOutOpen(
                Some(&mut speakers),
                WAVE_MAPPER,
                &format,
                0,
                0,
                CALLBACK_NULL,
            )
        };
        if answer != 0 {
            return Err(Silence::NoSpeakers);
        }
        Ok(Self {
            track,
            speakers,
            blocks: VecDeque::new(),
            start: 0.0,
            given: 0,
            paused: false,
        })
    }

    /// Plays from `at` seconds.
    pub fn play_from(&mut self, at: f64, volume: f32) {
        self.stop();
        self.track.seek(at);
        self.start = at;
        // Held back until there is something to play, so that it starts in one go.
        self.pause();
        self.keep_going(volume);
    }

    pub fn stop(&mut self) {
        unsafe { waveOutReset(self.speakers) };
        self.paused = false;
        self.clear(true);
        self.given = 0;
    }

    pub fn pause(&mut self) {
        if !self.paused {
            unsafe { waveOutPause(self.speakers) };
            self.paused = true;
        }
    }

    /// Hands over the next bit. Has to be called a few times a second.
    pub fn keep_going(&mut self, volume: f32) {
        self.clear(false);
        while self.given as f64 / f64::from(self.track.rate) < self.played() + AHEAD {
            let Some(mut sound) = self.track.next() else {
                break;
            };
            for value in &mut sound {
                *value = (f32::from(*value) * volume) as i16;
            }
            self.given += sound.len() as u64 / 2;
            let mut header = Box::new(WAVEHDR {
                lpData: windows::core::PSTR(sound.as_mut_ptr().cast()),
                dwBufferLength: sound.len() as u32 * 2,
                ..Default::default()
            });
            let given = unsafe {
                waveOutPrepareHeader(self.speakers, &mut *header, HEADER) == 0
                    && waveOutWrite(self.speakers, &mut *header, HEADER) == 0
            };
            if !given {
                // The speakers are gone. The picture goes on alone.
                unsafe { waveOutUnprepareHeader(self.speakers, &mut *header, HEADER) };
                self.track.ended = true;
                self.stop();
                return;
            }
            self.blocks.push_back(Block {
                header,
                _sound: sound,
            });
        }
        if self.paused {
            unsafe { waveOutRestart(self.speakers) };
            self.paused = false;
        }
    }

    fn clear(&mut self, all: bool) {
        while let Some(block) = self.blocks.front_mut() {
            // Windows changes this behind our back.
            let flags = unsafe { std::ptr::read_volatile(&raw const block.header.dwFlags) };
            if !all && flags & WHDR_DONE == 0 {
                break;
            }
            unsafe { waveOutUnprepareHeader(self.speakers, &mut *block.header, HEADER) };
            self.blocks.pop_front();
        }
    }

    /// Seconds heard since the start.
    fn played(&self) -> f64 {
        let mut time = MMTIME {
            wType: TIME_SAMPLES,
            ..Default::default()
        };
        let size = size_of::<MMTIME>() as u32;
        unsafe {
            if waveOutGetPosition(self.speakers, &mut time, size) != 0 || time.wType != TIME_SAMPLES
            {
                return 0.0;
            }
            f64::from(time.u.sample) / f64::from(self.track.rate)
        }
    }

    /// The moment of the video that is heard now. Nothing once the sound is over.
    pub fn at(&self) -> Option<f64> {
        (!self.track.ended || !self.blocks.is_empty()).then(|| self.start + self.played())
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.stop();
        unsafe { waveOutClose(self.speakers) };
    }
}

/// How loud videos are, until Vidocq is closed.
static VOLUME: AtomicU32 = AtomicU32::new(70);

pub fn volume() -> u32 {
    VOLUME.load(Ordering::Relaxed)
}

pub fn set_volume(volume: u32) {
    VOLUME.store(volume.min(100), Ordering::Relaxed);
}

/// Loudness is heard as steps of the same ratio, so the slider is bent.
pub fn strength(volume: u32) -> f32 {
    (volume as f32 / 100.0).powi(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One second of silence, then one second where every sample is 1000.
    fn wave(channels: u16) -> tempfile::TempPath {
        let rate = 8000_u32;
        let samples = rate as usize * channels as usize;
        let data: Vec<u8> = std::iter::repeat_n(0_i16, samples)
            .chain(std::iter::repeat_n(1000, samples))
            .flat_map(i16::to_le_bytes)
            .collect();
        let mut file = Vec::new();
        file.extend(b"RIFF");
        file.extend((36 + data.len() as u32).to_le_bytes());
        file.extend(b"WAVEfmt \x10\0\0\0\x01\0");
        file.extend(channels.to_le_bytes());
        file.extend(rate.to_le_bytes());
        file.extend((rate * u32::from(channels) * 2).to_le_bytes());
        file.extend((channels * 2).to_le_bytes());
        file.extend(b"\x10\0data");
        file.extend((data.len() as u32).to_le_bytes());
        file.extend(data);
        let saved = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
        std::fs::write(saved.path(), file).unwrap();
        // Windows only reads it once nothing holds it open for writing.
        saved.into_temp_path()
    }

    fn rest(track: &mut Track) -> Vec<i16> {
        std::iter::from_fn(|| track.next()).flatten().collect()
    }

    #[test]
    fn sound_starts_exactly_where_the_picture_is() {
        for channels in [1, 2] {
            let file = wave(channels);
            let mut track = Track::open(&file).unwrap();
            assert_eq!(rest(&mut track).len(), 2 * 8000 * 2);
            track.seek(0.75);
            let sound = rest(&mut track);
            assert_eq!(sound.len(), 10_000 * 2);
            assert_eq!(sound.iter().position(|&value| value != 0), Some(2000 * 2));
        }
    }

    #[test]
    fn files_without_readable_sound_are_told_apart() {
        let file = tempfile::Builder::new().suffix(".mp4").tempfile().unwrap();
        std::fs::write(file.path(), b"not a video").unwrap();
        assert_eq!(Track::open(file.path()).err(), Some(Silence::Unreadable));
    }

    #[test]
    fn surround_sound_is_mixed_to_both_sides() {
        assert_eq!(stereo(&[5, 7], 1), [5, 5, 7, 7]);
        // Speech is usually in the center, which has to stay on both sides.
        assert_eq!(stereo(&[0, 0, 1700, 0, 0, 0], 6), [700, 700]);
        assert_eq!(stereo(&[0, 0, 0, 0, 1700, 0], 6), [700, 0]);
        // Loud everywhere must not wrap around.
        assert_eq!(stereo(&[i16::MAX; 6], 6)[0], i16::MAX);
    }

    /// The videos in `VIDOCQ_SOUND_FOLDER` beep on every whole second.
    #[test]
    #[ignore]
    fn live_beeps_are_where_they_belong() {
        let folder = std::env::var_os("VIDOCQ_SOUND_FOLDER").unwrap();
        for entry in std::fs::read_dir(folder).unwrap().flatten() {
            match Track::open(&entry.path()) {
                Err(why) => println!("{:?}: {why:?}", entry.file_name()),
                Ok(mut track) => {
                    for from in [0.5, 3.5] {
                        track.seek(from);
                        let sound = rest(&mut track);
                        let loud = sound.iter().position(|value| value.abs() > 800).unwrap();
                        let after = loud as f64 / 2.0 / f64::from(track.rate);
                        println!("{:?} from {from}: beep after {after:.3}", entry.file_name());
                        assert!((after - 0.5).abs() < 0.06);
                    }
                }
            }
        }
    }

    /// Needs speakers, so it is run by hand: `VIDOCQ_SOUND_FILE` is a video of over 4 seconds.
    #[test]
    #[ignore]
    fn live_sound_keeps_time() {
        let path = std::env::var_os("VIDOCQ_SOUND_FILE").unwrap();
        let mut sound = Sound::open(Path::new(&path)).unwrap();
        sound.play_from(1.0, 0.0);
        let began = std::time::Instant::now();
        while began.elapsed().as_secs_f64() < 2.0 {
            std::thread::sleep(std::time::Duration::from_millis(30));
            sound.keep_going(0.0);
        }
        let at = sound.at().unwrap();
        assert!((2.7..3.1).contains(&at), "{at}");
        sound.pause();
        let held = sound.at().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!((sound.at().unwrap() - held).abs() < 0.05);
    }
}
