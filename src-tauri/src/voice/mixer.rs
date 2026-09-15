//! Mezcla de streams de audio de múltiples participantes.
//! Suma los frames PCM de cada peer y aplica hard-clip para evitar overflow
//! (design.md D7: suma real, sin AGC ni normalización).

/// Mezcla múltiples frames PCM en uno solo: suma elemento a elemento y
/// aplica hard-clip a `[-1.0, 1.0]`. Un único frame es la identidad (ningún
/// otro sumando). Sin entradas produce un frame vacío. Frames de distinta
/// longitud se suman hasta la longitud del más largo (design.md D7 asume
/// frames de 960 muestras; esto es defensivo, no la ruta esperada).
#[allow(dead_code)]
pub fn mix_frames(frames: &[Vec<f32>]) -> Vec<f32> {
    let max_len = frames.iter().map(Vec::len).max().unwrap_or(0);
    let mut mixed = vec![0.0f32; max_len];

    for frame in frames {
        for (sample, &value) in mixed.iter_mut().zip(frame.iter()) {
            *sample += value;
        }
    }

    for sample in mixed.iter_mut() {
        *sample = sample.clamp(-1.0, 1.0);
    }

    mixed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Task 2.1 [Req: Receive-Decode-Mix-Playback Pipeline — both scenarios].
    /// Pure table test per tasks.md 2.1: sum, positive clip, negative clip,
    /// empty input, single-frame identity (design.md D7: sum-then-hard-clip,
    /// no AGC, no normalization).
    #[test]
    fn mix_frames_table() {
        let cases: Vec<(&str, Vec<Vec<f32>>, Vec<f32>)> = vec![
            (
                "sum of two non-clipping frames",
                vec![vec![0.1, 0.2, -0.1], vec![0.2, 0.1, -0.2]],
                vec![0.3, 0.3, -0.3],
            ),
            (
                "positive sum clips at 1.0",
                vec![vec![0.7, 0.0], vec![0.7, 0.0]],
                vec![1.0, 0.0],
            ),
            (
                "negative sum clips at -1.0",
                vec![vec![-0.7], vec![-0.7]],
                vec![-1.0],
            ),
            ("empty input produces an empty frame", vec![], vec![]),
            (
                "single frame passes through unaltered (identity)",
                vec![vec![0.25, -0.5, 0.75]],
                vec![0.25, -0.5, 0.75],
            ),
        ];

        for (description, frames, expected) in cases {
            let mixed = mix_frames(&frames);
            assert_eq!(mixed, expected, "case failed: {description}");
        }
    }
}
