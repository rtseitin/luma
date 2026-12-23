//! Scanning SVG's numeric microsyntax ([SVG 2 §4.6][numbers]): numbers
//! like `-1.5e3`, `.5`, and the run-together forms path data allows
//! (`1.5.5` is two numbers, `1-2` is two numbers), separated by optional
//! whitespace and at most one comma.
//!
//! [numbers]: https://www.w3.org/TR/SVG2/paths.html#PathDataBNF

/// A cursor over an attribute value.
pub(crate) struct Scanner<'a> {
    s: &'a [u8],
    pub(crate) pos: usize,
}

pub(crate) fn is_wsp(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0C')
}

impl<'a> Scanner<'a> {
    pub(crate) fn new(s: &'a str) -> Self {
        Scanner {
            s: s.as_bytes(),
            pos: 0,
        }
    }

    pub(crate) fn at_end(&self) -> bool {
        self.pos >= self.s.len()
    }

    pub(crate) fn peek(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }

    pub(crate) fn skip_wsp(&mut self) {
        while self.peek().is_some_and(is_wsp) {
            self.pos += 1;
        }
    }

    /// Whitespace, then at most one comma, then whitespace.
    pub(crate) fn skip_comma_wsp(&mut self) {
        self.skip_wsp();
        if self.peek() == Some(b',') {
            self.pos += 1;
            self.skip_wsp();
        }
    }

    /// Consume `b` if it is next.
    pub(crate) fn eat(&mut self, b: u8) -> bool {
        if self.peek() == Some(b) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// A number at the cursor (no leading whitespace skipped). On failure
    /// the cursor does not move.
    pub(crate) fn number(&mut self) -> Option<f32> {
        let start = self.pos;
        let mut i = self.pos;
        if matches!(self.s.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let int_start = i;
        while self.s.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        let mut digits = i - int_start;
        if self.s.get(i) == Some(&b'.') {
            let frac_start = i + 1;
            let mut j = frac_start;
            while self.s.get(j).is_some_and(u8::is_ascii_digit) {
                j += 1;
            }
            if j > frac_start || digits > 0 {
                digits += j - frac_start;
                i = j;
            }
        }
        if digits == 0 {
            return None;
        }
        // An exponent only counts if digits follow, so `1em` stays `1` + `em`.
        if matches!(self.s.get(i), Some(b'e' | b'E')) {
            let mut j = i + 1;
            if matches!(self.s.get(j), Some(b'+' | b'-')) {
                j += 1;
            }
            let exp_start = j;
            while self.s.get(j).is_some_and(u8::is_ascii_digit) {
                j += 1;
            }
            if j > exp_start {
                i = j;
            }
        }
        let text = std::str::from_utf8(&self.s[start..i]).ok()?;
        let v: f32 = text.parse().ok()?;
        if !v.is_finite() {
            return None;
        }
        self.pos = i;
        Some(v)
    }

    /// A path-data flag: a single `0` or `1`, which may run straight into
    /// the next number (`a1 1 0 00 1 1`).
    pub(crate) fn flag(&mut self) -> Option<bool> {
        match self.peek()? {
            b'0' => {
                self.pos += 1;
                Some(false)
            }
            b'1' => {
                self.pos += 1;
                Some(true)
            }
            _ => None,
        }
    }

    /// The rest of the input from the cursor.
    pub(crate) fn rest(&self) -> &'a str {
        std::str::from_utf8(&self.s[self.pos.min(self.s.len())..]).unwrap_or("")
    }
}

/// Parse a list of numbers separated by commas and/or whitespace. `None`
/// if anything else appears.
pub(crate) fn number_list(s: &str) -> Option<Vec<f32>> {
    let mut sc = Scanner::new(s);
    let mut out = Vec::new();
    sc.skip_wsp();
    while !sc.at_end() {
        out.push(sc.number()?);
        sc.skip_comma_wsp();
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(s: &str) -> Vec<f32> {
        let mut sc = Scanner::new(s);
        let mut out = Vec::new();
        loop {
            sc.skip_comma_wsp();
            match sc.number() {
                Some(v) => out.push(v),
                None => break,
            }
        }
        out
    }

    #[test]
    fn number_forms() {
        assert_eq!(
            all("1 -2 +3 .5 -.5 1.5e2 1E-1 7."),
            [1.0, -2.0, 3.0, 0.5, -0.5, 150.0, 0.1, 7.0]
        );
        assert_eq!(all("1.5.5-1-2"), [1.5, 0.5, -1.0, -2.0]);
        assert_eq!(all("1,2 , 3"), [1.0, 2.0, 3.0]);
        assert_eq!(all("1e"), [1.0], "dangling exponent is not consumed");
        assert_eq!(all("."), [] as [f32; 0]);
        assert_eq!(all("-"), [] as [f32; 0]);
        assert_eq!(all("1e999"), [] as [f32; 0], "overflow is rejected");
    }

    #[test]
    fn units_after_numbers_are_left() {
        let mut sc = Scanner::new("12em");
        assert_eq!(sc.number(), Some(12.0));
        assert_eq!(sc.rest(), "em");
    }

    #[test]
    fn lists() {
        assert_eq!(number_list(" 0 0,10 20 "), Some(vec![0.0, 0.0, 10.0, 20.0]));
        assert_eq!(number_list("0 x"), None);
        assert_eq!(number_list(""), Some(vec![]));
    }
}
