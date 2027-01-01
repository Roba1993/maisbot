//! Output of commands at a size that a model can still work with.
/// Keeps the first and last `half` bytes.
pub struct Clipped {
    half: usize,
    head: Vec<u8>,
    tail: Vec<u8>,
    pub cut: usize,
}

impl Clipped {
    pub fn new(half: usize) -> Self {
        Self { half, head: Vec::new(), tail: Vec::new(), cut: 0 }
    }

    pub fn push(&mut self, data: &[u8]) {
        let (head, rest) = data.split_at(data.len().min(self.half - self.head.len()));
        self.head.extend_from_slice(head);
        self.tail.extend_from_slice(rest);
        let extra = self.tail.len().saturating_sub(self.half);
        self.tail.drain(..extra);
        self.cut += extra;
    }

    pub fn text(&self) -> String {
        if self.cut == 0 {
            return String::from_utf8_lossy(&[&self.head[..], &self.tail].concat()).into_owned();
        }
        let (head, tail) = (String::from_utf8_lossy(&self.head), String::from_utf8_lossy(&self.tail));
        format!("{head}\n[... {} bytes cut ...]\n{tail}", self.cut)
    }

    /// The whole output, or `None` if something was cut.
    pub fn whole(self) -> Option<Vec<u8>> {
        (self.cut == 0).then(|| [self.head, self.tail].concat())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_output_keeps_both_ends() {
        let mut clipped = Clipped::new(4);
        for byte in b"abcdefghijkl" {
            clipped.push(&[*byte]);
        }
        assert_eq!(clipped.text(), "abcd\n[... 4 bytes cut ...]\nijkl");
        assert!(clipped.whole().is_none());
        let mut short = Clipped::new(4);
        short.push(b"abcdefgh");
        assert_eq!(short.whole().unwrap(), b"abcdefgh");
    }
}
