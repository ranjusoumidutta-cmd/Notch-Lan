//! Microphone capture via WASAPI (shared mode, default recording device).
//!
//! The audio engine converts to 16 kHz mono 16-bit PCM for us
//! (AUTOCONVERTPCM), which is exactly what speech-to-text wants, and wakes
//! the capture thread through an event — no polling.

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

pub const SAMPLE_RATE: u32 = 16_000;
pub const MUTED: &str = "Your microphone is muted in Windows";
/// Loudness is reported this often (samples).
const LEVEL_WINDOW: usize = SAMPLE_RATE as usize / 25;

/// Record until `stop` is set or `max_secs` is reached. `on_level` gets a
/// 0..1 loudness about 25 times per second. COM must be initialised on the
/// calling thread.
pub fn capture(stop: &AtomicBool, max_secs: u32, mut on_level: impl FnMut(f32)) -> Result<Vec<i16>, String> {
    capture_windows(stop, max_secs, |w| on_level(level(w)))
}

/// p572: as `capture`, but `on_window` gets each short window of sound itself (about 25 a second), so the caller
/// can hear more than how loud it is (see `tone`).
pub fn capture_windows(
    stop: &AtomicBool,
    max_secs: u32,
    mut on_window: impl FnMut(&[i16]),
) -> Result<Vec<i16>, String> {
    let max = (max_secs * SAMPLE_RATE) as usize;
    let mut out: Vec<i16> = Vec::with_capacity(SAMPLE_RATE as usize * 30);
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| format!("audio: {e}"))?;
        let device =
            enumerator.GetDefaultAudioEndpoint(eCapture, eConsole).map_err(|_| "No microphone found".to_string())?;
        // a muted endpoint records pure silence; say so instead
        if let Ok(vol) = device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
            if vol.GetMute().is_ok_and(|m| m.as_bool()) {
                return Err(MUTED.to_string());
            }
        }
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|e| format!("microphone: {e}"))?;
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client
            .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None)
            .map_err(|e| format!("microphone unavailable: {e}"))?;
        let event = CreateEventW(None, false, false, None).map_err(|e| e.to_string())?;
        let result = (|| -> Result<(), String> {
            client.SetEventHandle(event).map_err(|e| e.to_string())?;
            let cap: IAudioCaptureClient = client.GetService().map_err(|e| e.to_string())?;
            client.Start().map_err(|e| format!("microphone: {e}"))?;
            let mut window_start = 0usize;
            while !stop.load(Ordering::Relaxed) && out.len() < max {
                if WaitForSingleObject(event, 200) != WAIT_OBJECT_0 {
                    continue;
                }
                loop {
                    let n = cap.GetNextPacketSize().map_err(|e| e.to_string())?;
                    if n == 0 {
                        break;
                    }
                    let mut data: *mut u8 = std::ptr::null_mut();
                    let (mut frames, mut bflags) = (0u32, 0u32);
                    cap.GetBuffer(&mut data, &mut frames, &mut bflags, None, None).map_err(|e| e.to_string())?;
                    if bflags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                        out.extend(std::iter::repeat_n(0, frames as usize));
                    } else {
                        out.extend_from_slice(std::slice::from_raw_parts(data as *const i16, frames as usize));
                    }
                    cap.ReleaseBuffer(frames).map_err(|e| e.to_string())?;
                }
                while out.len() - window_start >= LEVEL_WINDOW {
                    on_window(&out[window_start..window_start + LEVEL_WINDOW]);
                    window_start += LEVEL_WINDOW;
                }
            }
            let _ = client.Stop();
            Ok(())
        })();
        let _ = CloseHandle(event);
        result?;
    }
    out.truncate(max);
    Ok(out)
}

/// Root mean square of 16-bit samples, 0..1.
pub fn rms(s: &[i16]) -> f32 {
    if s.is_empty() {
        return 0.0;
    }
    let sum: f64 = s.iter().map(|&v| (v as f64 / 32768.0).powi(2)).sum();
    (sum / s.len() as f64).sqrt() as f32
}

/// Perceptual 0..1 level: -50 dBFS (room noise) .. -12 dBFS (loud speech).
pub fn level(s: &[i16]) -> f32 {
    let db = 20.0 * rms(s).max(1e-6).log10();
    ((db + 50.0) / 38.0).clamp(0.0, 1.0)
}

/// p572: what a voice sounds like in one short window (16 kHz): how much of it is bass (under about 300 Hz) and how
/// much is treble (over about 2 kHz), each 0 - 1, and its pitch (0 for a low voice, about 85 Hz, to 1 for a high
/// one, about 320 Hz; below 0 when there is no clear pitch, as in "s" or silence). Cheap enough for every window, and
/// it needs no memory of its own.
pub fn tone(s: &[i16]) -> [f32; 3] {
    const N: usize = LEVEL_WINDOW;
    let n = s.len().min(N);
    if n < 400 {
        return [0.5, 0.2, -1.0];
    }
    let mut buf = [0f32; N];
    let x = &mut buf[..n];
    for (o, &v) in x.iter_mut().zip(s) {
        *o = v as f32 / 32768.0;
    }
    let mean = x.iter().sum::<f32>() / n as f32;
    for o in x.iter_mut() {
        *o -= mean;
    }
    // one-pole filters: under 300 Hz, and over 2 kHz (what is left above a 2 kHz low-pass)
    let pole = |hz: f32| (-2.0 * std::f32::consts::PI * hz / SAMPLE_RATE as f32).exp();
    let (al, ah) = (pole(300.0), pole(2000.0));
    let (mut lp, mut lp2) = (0f32, 0f32);
    let (mut e, mut el, mut eh) = (1e-9f32, 0f32, 0f32);
    for &v in x.iter() {
        lp = lp * al + v * (1.0 - al);
        lp2 = lp2 * ah + v * (1.0 - ah);
        let hp = v - lp2;
        e += v * v;
        el += lp * lp;
        eh += hp * hp;
    }
    // (speech: bass about a third to nearly all of it, treble a few percent, more in "s" and "t")
    let bass = ((el / e - 0.2) / 0.7).clamp(0.0, 1.0);
    let treb = ((eh / e).sqrt() / 0.7).clamp(0.0, 1.0);
    // the pitch: where the window best matches itself shifted (85 - 320 Hz), taking the shortest shift that is
    // nearly as good as the best (so a voice is not heard an octave too low)
    const LO: usize = 50;
    const HI: usize = 188;
    let hi = HI.min(n / 2);
    let mut r = [0f32; HI + 1];
    let mut best = 0f32;
    for lag in LO..=hi {
        let (mut xy, mut xx, mut yy) = (0f32, 1e-9f32, 1e-9f32);
        for (a, b) in x[..n - lag].iter().zip(&x[lag..]) {
            xy += a * b;
            xx += a * a;
            yy += b * b;
        }
        r[lag] = xy / (xx * yy).sqrt();
        best = best.max(r[lag]);
    }
    let mut pitch = -1.0;
    if best > 0.45 {
        for lag in LO + 1..hi {
            if r[lag] >= 0.88 * best && r[lag] >= r[lag - 1] && r[lag] >= r[lag + 1] {
                let f0 = SAMPLE_RATE as f32 / lag as f32;
                pitch = ((f0 / 85.0).ln() / (320.0f32 / 85.0).ln()).clamp(0.0, 1.0);
                break;
            }
        }
    }
    [bass, treb, pitch]
}

/// 16-bit mono PCM wrapped in a RIFF/WAVE header.
pub fn wav(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut w = Vec::with_capacity(44 + data_len as usize);
    w.extend(b"RIFF");
    w.extend((36 + data_len).to_le_bytes());
    w.extend(b"WAVEfmt ");
    w.extend(16u32.to_le_bytes());
    w.extend(1u16.to_le_bytes()); // PCM
    w.extend(1u16.to_le_bytes()); // mono
    w.extend(SAMPLE_RATE.to_le_bytes());
    w.extend((SAMPLE_RATE * 2).to_le_bytes());
    w.extend(2u16.to_le_bytes());
    w.extend(16u16.to_le_bytes());
    w.extend(b"data");
    w.extend(data_len.to_le_bytes());
    for s in samples {
        w.extend(s.to_le_bytes());
    }
    w
}

/// Whether the default speakers (`mic` false) or the microphone are muted (None: there is none). For a thread that has COM already.
pub fn endpoint_muted(en: &IMMDeviceEnumerator, mic: bool) -> Option<bool> {
    use windows::Win32::Media::Audio::eRender;
    unsafe {
        let device = en.GetDefaultAudioEndpoint(if mic { eCapture } else { eRender }, eConsole).ok()?;
        let vol: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).ok()?;
        vol.GetMute().ok().map(|m| m.as_bool())
    }
}

/// Mute or unmute and/or set the volume of the default speakers (`mic` false) or microphone (`mic` true).
/// Says in a short phrase what it did. Safe to call from any thread.
pub fn endpoint_set(mic: bool, mute: Option<bool>, volume: Option<f32>) -> Result<String, String> {
    use windows::Win32::Media::Audio::eRender;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    let name = if mic { "microphone" } else { "speakers" };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| format!("audio: {e}"))?;
        let flow = if mic { eCapture } else { eRender };
        let device = enumerator.GetDefaultAudioEndpoint(flow, eConsole).map_err(|_| format!("No {name} found"))?;
        let vol: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).map_err(|e| format!("audio: {e}"))?;
        let mut said: Vec<String> = Vec::new();
        if let Some(v) = volume {
            let v = v.clamp(0.0, 1.0);
            vol.SetMasterVolumeLevelScalar(v, std::ptr::null()).map_err(|e| e.to_string())?;
            said.push(format!("{name} volume set to {:.0}%", v * 100.0));
        }
        if let Some(m) = mute {
            vol.SetMute(m, std::ptr::null()).map_err(|e| e.to_string())?;
            said.push(format!("{name} {}", if m { "muted" } else { "unmuted" }));
        }
        Ok(said.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_and_levels() {
        let w = wav(&[0, 1, -1]);
        assert_eq!(w.len(), 44 + 6);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(w[40..44].try_into().unwrap()), 6);
        assert_eq!(level(&[0; 100]), 0.0);
        assert!(level(&[16_000, -16_000]) > 0.9);
        assert!((rms(&[16384, -16384]) - 0.5).abs() < 1e-3);
    }
}
