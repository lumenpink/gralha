use std::f64::consts::PI;

use crate::domain::chunking::{cosine_similarity, l2_normalize};
use crate::domain::transcript::SpeakerTurn;

/// Região de fala detectada dentro de uma janela do modelo de segmentação.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeechRegion {
    pub start: f64,
    pub end: f64,
    pub local_speaker: usize,
}

/// Decodifica saídas powerset de 7 classes do `pyannote-segmentation-3.0`:
/// 0=silêncio, 1=spk0, 2=spk1, 3=spk2, 4=spk0+1, 5=spk0+2, 6=spk1+2.
#[must_use]
pub fn decode_pyannote_powerset(
    frames: &[[f32; 7]],
    window_start_secs: f64,
    frame_step_secs: f64,
) -> Vec<SpeechRegion> {
    if frames.is_empty() || frame_step_secs <= 0.0 {
        return Vec::new();
    }

    let mut regions: Vec<SpeechRegion> = Vec::new();
    for spk in 0..3usize {
        let mut active_start: Option<f64> = None;
        for (idx, logits) in frames.iter().enumerate() {
            let class_idx = argmax_7(logits);
            let is_active = powerset_has_speaker(class_idx, spk);
            let t = window_start_secs + (idx as f64) * frame_step_secs;

            match (active_start, is_active) {
                (None, true) => active_start = Some(t),
                (Some(s), false) => {
                    if t - s >= 0.35 {
                        regions.push(SpeechRegion {
                            start: s,
                            end: t,
                            local_speaker: spk,
                        });
                    }
                    active_start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = active_start {
            let end_t = window_start_secs + (frames.len() as f64) * frame_step_secs;
            if end_t - s >= 0.35 {
                regions.push(SpeechRegion {
                    start: s,
                    end: end_t,
                    local_speaker: spk,
                });
            }
        }
    }

    regions.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    merge_close_regions(regions, 0.25)
}

fn argmax_7(logits: &[f32; 7]) -> usize {
    let mut best_i = 0;
    let mut best_v = logits[0];
    for (i, &v) in logits.iter().enumerate().skip(1) {
        if v > best_v {
            best_v = v;
            best_i = i;
        }
    }
    best_i
}

fn powerset_has_speaker(class_idx: usize, spk: usize) -> bool {
    match class_idx {
        1 => spk == 0,
        2 => spk == 1,
        3 => spk == 2,
        4 => spk == 0 || spk == 1,
        5 => spk == 0 || spk == 2,
        6 => spk == 1 || spk == 2,
        _ => false,
    }
}

fn merge_close_regions(regions: Vec<SpeechRegion>, max_gap: f64) -> Vec<SpeechRegion> {
    let mut merged: Vec<SpeechRegion> = Vec::new();
    for reg in regions {
        if let Some(prev) = merged
            .iter_mut()
            .rev()
            .find(|r| r.local_speaker == reg.local_speaker && (reg.start - r.end) <= max_gap)
        {
            prev.end = prev.end.max(reg.end);
        } else {
            merged.push(reg);
        }
    }
    merged
}

/// Extrai 80 bancos log-Mel (compatível com Kaldi/3DSpeaker 16 kHz) com CMVN por segmento.
#[must_use]
pub fn compute_fbank_80(samples_16k: &[f32]) -> Vec<[f32; 80]> {
    const WIN_LEN: usize = 400; // 25 ms @ 16 kHz
    const HOP_LEN: usize = 160; // 10 ms @ 16 kHz
    const N_FFT: usize = 512;
    const NUM_BINS: usize = N_FFT / 2 + 1;
    const NUM_MELS: usize = 80;

    if samples_16k.len() < WIN_LEN {
        return Vec::new();
    }

    let hamming: Vec<f64> = (0..WIN_LEN)
        .map(|n| 0.54 - 0.46 * (2.0 * PI * n as f64 / (WIN_LEN - 1) as f64).cos())
        .collect();
    let mel_filters = build_mel_filterbank(16_000.0, N_FFT, NUM_MELS, 20.0, 7600.0);

    let num_frames = (samples_16k.len() - WIN_LEN) / HOP_LEN + 1;
    let mut frames = Vec::with_capacity(num_frames);
    let mut mean = [0.0_f64; NUM_MELS];

    let mut fft_re = [0.0_f64; N_FFT];
    let mut fft_im = [0.0_f64; N_FFT];

    for f_idx in 0..num_frames {
        let offset = f_idx * HOP_LEN;
        fft_re.fill(0.0);
        fft_im.fill(0.0);

        for i in 0..WIN_LEN {
            let cur = f64::from(samples_16k[offset + i]);
            let prev = if i == 0 && offset == 0 {
                cur
            } else {
                f64::from(samples_16k[offset + i - 1])
            };
            fft_re[i] = (cur - 0.97 * prev) * hamming[i];
        }

        fft_radix2_512(&mut fft_re, &mut fft_im);

        let mut pow_spec = [0.0_f64; NUM_BINS];
        for (k, p) in pow_spec.iter_mut().enumerate() {
            *p = fft_re[k] * fft_re[k] + fft_im[k] * fft_im[k];
        }

        let mut mel_frame = [0.0_f32; NUM_MELS];
        for (m, weights) in mel_filters.iter().enumerate() {
            let energy: f64 = weights
                .iter()
                .zip(pow_spec.iter())
                .map(|(w, p)| w * p)
                .sum();
            let log_e = (energy + 1e-10).ln();
            mean[m] += log_e;
            mel_frame[m] = log_e as f32;
        }
        frames.push(mel_frame);
    }

    let inv_n = 1.0 / (frames.len() as f64);
    for frame in &mut frames {
        for (m, val) in frame.iter_mut().enumerate() {
            *val -= (mean[m] * inv_n) as f32;
        }
    }
    frames
}

fn hz_to_mel(hz: f64) -> f64 {
    2595.0 * (1.0 + hz / 700.0).log10()
}

fn mel_to_hz(mel: f64) -> f64 {
    700.0 * (10.0_f64.powf(mel / 2595.0) - 1.0)
}

fn build_mel_filterbank(
    sample_rate: f64,
    n_fft: usize,
    n_mels: usize,
    f_min: f64,
    f_max: f64,
) -> Vec<Vec<f64>> {
    let n_bins = n_fft / 2 + 1;
    let mel_min = hz_to_mel(f_min);
    let mel_max = hz_to_mel(f_max);
    let mut bin_points = Vec::with_capacity(n_mels + 2);
    for i in 0..(n_mels + 2) {
        let mel = mel_min + (mel_max - mel_min) * (i as f64) / ((n_mels + 1) as f64);
        let hz = mel_to_hz(mel);
        let bin = ((n_fft as f64 + 1.0) * hz / sample_rate).floor() as usize;
        bin_points.push(bin.min(n_bins - 1));
    }

    let mut bank = vec![vec![0.0_f64; n_bins]; n_mels];
    for m in 0..n_mels {
        let left = bin_points[m];
        let center = bin_points[m + 1];
        let right = bin_points[m + 2];
        if center > left {
            for (k, val) in bank[m].iter_mut().enumerate().take(center).skip(left) {
                *val = (k - left) as f64 / (center - left) as f64;
            }
        }
        if right > center {
            for (k, val) in bank[m].iter_mut().enumerate().take(right + 1).skip(center) {
                *val = (right - k) as f64 / (right - center) as f64;
            }
        }
    }
    bank
}

fn fft_radix2_512(re: &mut [f64; 512], im: &mut [f64; 512]) {
    let n = 512usize;
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let mut len = 2usize;
    while len <= n {
        let half = len / 2;
        let angle = -2.0 * PI / (len as f64);
        let (wlen_im, wlen_re) = angle.sin_cos();
        let mut i = 0usize;
        while i < n {
            let mut w_re = 1.0_f64;
            let mut w_im = 0.0_f64;
            for k in 0..half {
                let even = i + k;
                let odd = even + half;
                let t_re = re[odd] * w_re - im[odd] * w_im;
                let t_im = re[odd] * w_im + im[odd] * w_re;
                re[odd] = re[even] - t_re;
                im[odd] = im[even] - t_im;
                re[even] += t_re;
                im[even] += t_im;
                let next_w_re = w_re * wlen_re - w_im * wlen_im;
                w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_w_re;
            }
            i += len;
        }
        len <<= 1;
    }
}

/// Agrupa embeddings L2 de regiões de fala por similaridade cosseno com centroides incrementais.
#[must_use]
pub fn cluster_speaker_embeddings(
    regions: &[(f64, f64, Vec<f32>)],
    cosine_threshold: f32,
) -> Vec<SpeakerTurn> {
    struct Cluster {
        centroid: Vec<f32>,
        count: usize,
    }

    let mut clusters: Vec<Cluster> = Vec::new();
    let mut turns = Vec::with_capacity(regions.len());

    for (start, end, emb) in regions {
        let mut norm_emb = emb.clone();
        l2_normalize(&mut norm_emb);

        let duration = *end - *start;
        let mut best_cluster: Option<(usize, f32)> = None;
        let mut closest_any: Option<(usize, f32)> = None;
        for (idx, cl) in clusters.iter().enumerate() {
            let sim = cosine_similarity(&cl.centroid, &norm_emb);
            if closest_any.is_none_or(|(_, best)| sim > best) {
                closest_any = Some((idx, sim));
            }
            if sim >= cosine_threshold && best_cluster.is_none_or(|(_, best)| sim > best) {
                best_cluster = Some((idx, sim));
            }
        }

        let spk_idx = match best_cluster {
            Some((idx, _)) => {
                let cl = &mut clusters[idx];
                let prev_w = cl.count as f32;
                for (c, x) in cl.centroid.iter_mut().zip(norm_emb.iter()) {
                    *c = (*c * prev_w + *x) / (prev_w + 1.0);
                }
                l2_normalize(&mut cl.centroid);
                cl.count += 1;
                idx
            }
            None if duration < 1.2 && closest_any.is_some() => closest_any.unwrap().0,
            None => {
                clusters.push(Cluster {
                    centroid: norm_emb,
                    count: 1,
                });
                clusters.len() - 1
            }
        };

        turns.push(SpeakerTurn {
            start: *start,
            end: *end,
            speaker: format!("SPEAKER_{spk_idx:02}"),
        });
    }

    turns
}
