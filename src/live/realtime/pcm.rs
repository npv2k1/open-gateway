use base64::{engine::general_purpose::STANDARD, Engine};

pub(super) fn decode(value: &serde_json::Value) -> Result<Vec<u8>, &'static str> {
    let data = value.as_str().ok_or("Expected a base64 audio string")?;
    STANDARD.decode(data).map_err(|_| "Invalid base64 audio")
}

pub(super) fn encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

// Average each output interval, carrying fractional intervals between packets.
pub(super) struct Resampler {
    input_rate: u32,
    output_rate: u32,
    weight: u32,
    sum: i64,
}

impl Resampler {
    pub(super) fn new(input_rate: u32, output_rate: u32) -> Self {
        Self {
            input_rate,
            output_rate,
            weight: 0,
            sum: 0,
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) -> Result<Vec<u8>, &'static str> {
        let (pairs, remainder) = bytes.as_chunks::<2>();
        if !remainder.is_empty() {
            return Err("PCM16 audio must contain whole samples");
        }
        let mut result = Vec::new();
        for &pair in pairs {
            let sample = i64::from(i16::from_le_bytes(pair));
            let mut remaining = self.output_rate;
            while remaining > 0 {
                let weight = remaining.min(self.input_rate - self.weight);
                self.weight += weight;
                remaining -= weight;
                self.sum += sample * i64::from(weight);
                if self.weight == self.input_rate {
                    let averaged = (self.sum / i64::from(self.input_rate)) as i16;
                    result.extend_from_slice(&averaged.to_le_bytes());
                    self.weight = 0;
                    self.sum = 0;
                }
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_retains_phase_across_transport_frames() {
        let input: Vec<_> = [300i16, 600, 900]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        let mut down = Resampler::new(24_000, 16_000);
        let mut result = down.push(&input[..2]).unwrap();
        assert!(result.is_empty());
        result.extend(down.push(&input[2..]).unwrap());
        assert_eq!(
            result,
            [400i16, 800]
                .into_iter()
                .flat_map(i16::to_le_bytes)
                .collect::<Vec<_>>()
        );
        let mut up = Resampler::new(16_000, 24_000);
        assert_eq!(
            up.push(&result).unwrap(),
            [400i16, 600, 800]
                .into_iter()
                .flat_map(i16::to_le_bytes)
                .collect::<Vec<_>>()
        );
        assert!(up.push(&[0]).is_err());
    }
}
