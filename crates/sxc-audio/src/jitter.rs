use std::collections::BTreeMap;

/// Sequence-ordered audio jitter buffer producing fixed-size PCM16 chunks.
pub struct AudioJitterBuffer {
    packets: BTreeMap<u64, Vec<i16>>,
    next_expected_seq: Option<u64>,
    target_packets: usize,
    max_packets: usize,
    primed: bool,
}

impl AudioJitterBuffer {
    pub fn new(target_packets: usize, max_packets: usize) -> Self {
        Self {
            packets: BTreeMap::new(),
            next_expected_seq: None,
            target_packets: target_packets.max(1),
            max_packets: max_packets.max(target_packets + 2),
            primed: false,
        }
    }

    pub fn push(&mut self, seq: u64, pcm: Vec<i16>) {
        if self.primed {
            if let Some(expected) = self.next_expected_seq {
                if seq + 30 < expected || seq > expected + 12 {
                    // Sender restarted or jumped across a large gap: resync cleanly
                    self.packets.clear();
                    self.primed = false;
                    self.next_expected_seq = Some(seq);
                } else if seq < expected {
                    // Late/stale packet
                    return;
                }
            }
        }

        self.packets.insert(seq, pcm);

        if !self.primed {
            self.next_expected_seq = self.packets.keys().next().copied();
        } else if self.next_expected_seq.is_none() {
            self.next_expected_seq = Some(seq);
        }

        if self.packets.len() >= self.target_packets {
            self.primed = true;
        }

        // Trim overflow from the oldest entries
        while self.packets.len() > self.max_packets {
            if let Some((&oldest_seq, _)) = self.packets.iter().next() {
                self.packets.remove(&oldest_seq);
                self.next_expected_seq = Some(oldest_seq + 1);
            }
        }
    }

    /// Pops the next `expected_samples` frame, returning silence on priming or packet loss.
    pub fn pop_or_silence(&mut self, expected_samples: usize) -> Vec<i16> {
        if !self.primed {
            return vec![0; expected_samples];
        }

        let Some(expected_seq) = self.next_expected_seq else {
            return vec![0; expected_samples];
        };

        if let Some(pcm) = self.packets.remove(&expected_seq) {
            self.next_expected_seq = Some(expected_seq + 1);
            return pcm;
        }

        // Check if queue drained completely
        if self.packets.is_empty() {
            self.primed = false;
            return vec![0; expected_samples];
        }

        // Packet `expected_seq` was lost while future packets exist: emit silence and advance
        self.next_expected_seq = Some(expected_seq + 1);
        vec![0; expected_samples]
    }

    pub fn buffered_packets(&self) -> usize {
        self.packets.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_buffer_reorders_out_of_order_packets() {
        let mut jb = AudioJitterBuffer::new(3, 8);
        jb.push(2, vec![3, 3]);
        jb.push(0, vec![1, 1]);
        jb.push(1, vec![2, 2]);

        assert_eq!(jb.pop_or_silence(2), vec![1, 1]);
        assert_eq!(jb.pop_or_silence(2), vec![2, 2]);
        assert_eq!(jb.pop_or_silence(2), vec![3, 3]);
    }

    #[test]
    fn jitter_buffer_conceals_lost_packet_with_silence() {
        let mut jb = AudioJitterBuffer::new(2, 8);
        jb.push(0, vec![100, 100]);
        jb.push(2, vec![300, 300]); // seq 1 lost
        jb.push(3, vec![400, 400]);

        assert_eq!(jb.pop_or_silence(2), vec![100, 100]);
        assert_eq!(jb.pop_or_silence(2), vec![0, 0]); // lost seq 1 -> silence
        assert_eq!(jb.pop_or_silence(2), vec![300, 300]);
        assert_eq!(jb.pop_or_silence(2), vec![400, 400]);
    }

    #[test]
    fn jitter_buffer_trims_overflow() {
        let mut jb = AudioJitterBuffer::new(2, 4);
        for seq in 0..10u64 {
            jb.push(seq, vec![seq as i16; 4]);
        }
        assert!(jb.buffered_packets() <= 4);
    }

    #[test]
    fn jitter_buffer_resyncs_on_sequence_reset_and_large_gap() {
        let mut jb = AudioJitterBuffer::new(2, 10);
        for seq in 100..104u64 {
            jb.push(seq, vec![seq as i16; 2]);
        }
        assert_eq!(jb.pop_or_silence(2), vec![100, 100]);

        // Sender restarts sequence from 0
        jb.push(0, vec![7, 7]);
        jb.push(1, vec![8, 8]);
        assert_eq!(jb.pop_or_silence(2), vec![7, 7]);
        assert_eq!(jb.pop_or_silence(2), vec![8, 8]);

        // Large forward jump > 12 packets resyncs without getting stuck
        jb.push(200, vec![99, 99]);
        jb.push(201, vec![100, 100]);
        assert_eq!(jb.pop_or_silence(2), vec![99, 99]);
        assert_eq!(jb.pop_or_silence(2), vec![100, 100]);
    }
}
