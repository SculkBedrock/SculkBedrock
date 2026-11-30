//! 标准 Java 数据包噪声定义（`firstOctave` + `amplitudes`）及版本包兼容读取。
//!
//! Canonical Java datapack noise definition (`firstOctave` + `amplitudes`) with
//! compatibility normalization for existing version pack schemas.

use serde::{Deserialize, Serialize};

/// 归一化后的标准噪声定义，对应 Java `NormalNoise.NoiseParameters`。
///
/// Canonical noise definition corresponding to Java datapack `worldgen/noise/*.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoiseParameters {
    #[serde(rename = "firstOctave", alias = "first_octave")]
    pub first_octave: i32,
    pub amplitudes: Vec<f64>,
}

/// 版本包旧版自定义格式兼容体（`base_octave`, `octave_count`, `base_amplitude`, `amplitude_modifiers`）。
#[derive(Debug, Deserialize)]
struct LegacyPackNoiseParameters {
    base_octave: i32,
    #[serde(default)]
    octave_count: Option<usize>,
    base_amplitude: f64,
    #[serde(default)]
    amplitude_modifiers: Vec<f64>,
}

impl NoiseParameters {
    /// 由 26.3 的 `base_octave` / `base_amplitude`（+ 可选 `octave_count` / `amplitude_modifiers`）
    /// 归一化为 `firstOctave` + `amplitudes`。
    pub fn from_parts(
        base_octave: i32,
        octave_count: Option<usize>,
        base_amplitude: f64,
        amplitude_modifiers: &[f64],
    ) -> Self {
        let count = octave_count.unwrap_or_else(|| amplitude_modifiers.len().max(1));
        let mut modifiers = Vec::with_capacity(count);
        for i in 0..count {
            modifiers.push(amplitude_modifiers.get(i).copied().unwrap_or(1.0));
        }
        let parity_base =
            crate::noise::double_perlin::parity_base_amplitude(base_octave, &modifiers);
        let scale = if parity_base == 0.0 || (base_amplitude - parity_base).abs() <= 1e-12 {
            1.0
        } else {
            base_amplitude / parity_base
        };
        Self {
            first_octave: base_octave,
            amplitudes: modifiers.into_iter().map(|m| m * scale).collect(),
        }
    }

    /// 从已解析的 JSON 值读取噪声参数（同时支持 `firstOctave`/`amplitudes` 与 26.3 的
    /// `base_octave`/`base_amplitude` 两种形状）。
    pub fn from_value(v: &serde_json::Value) -> Option<Self> {
        if let (Some(first), Some(amps)) = (
            v.get("firstOctave").and_then(|x| x.as_i64()),
            v.get("amplitudes").and_then(|x| x.as_array()),
        ) {
            return Some(Self {
                first_octave: first as i32,
                amplitudes: amps.iter().filter_map(|x| x.as_f64()).collect(),
            });
        }
        let base_octave = v.get("base_octave")?.as_i64()? as i32;
        let base_amplitude = v.get("base_amplitude")?.as_f64()?;
        let octave_count = v
            .get("octave_count")
            .and_then(|x| x.as_u64())
            .map(|n| n as usize);
        let modifiers: Vec<f64> = v
            .get("amplitude_modifiers")
            .and_then(|x| x.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_f64()).collect())
            .unwrap_or_default();
        Some(Self::from_parts(
            base_octave,
            octave_count,
            base_amplitude,
            &modifiers,
        ))
    }

    /// 优先按标准 Java Datapack JSON 解析；在允许兼容模式时回退版本包旧键格式。
    pub fn parse_json_bytes(
        bytes: &[u8],
        allow_legacy_adapter: bool,
    ) -> Result<Self, serde_json::Error> {
        if let Ok(java) = serde_json::from_slice::<NoiseParameters>(bytes) {
            return Ok(java);
        }
        if !allow_legacy_adapter {
            return serde_json::from_slice::<NoiseParameters>(bytes);
        }
        let legacy: LegacyPackNoiseParameters = serde_json::from_slice(bytes)?;
        Ok(Self::from_parts(
            legacy.base_octave,
            legacy.octave_count,
            legacy.base_amplitude,
            &legacy.amplitude_modifiers,
        ))
    }
}
