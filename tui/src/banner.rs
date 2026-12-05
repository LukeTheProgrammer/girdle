//! The art shown when a new session starts. It lives in `assets/banner.txt` and is built
//! into the binary.

/// The art, as drawn in `assets/banner.txt`.
pub const ART: &str = include_str!("../assets/banner.txt");

/// The widest line of the art, in columns. The art is plain ASCII, so characters and
/// columns are the same.
pub fn width() -> usize {
    ART.lines()
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0)
}

/// Whether the art fits a terminal `columns` wide without wrapping.
pub fn fits(columns: u16) -> bool {
    usize::from(columns) >= width()
}

/// The line under the art.
pub fn info(environment: &str, model: &str) -> String {
    format!("v{} · {environment} · {model}", env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_art_is_plain_and_fits_a_normal_terminal() {
        assert!(
            ART.is_ascii(),
            "non-ASCII characters may render at the wrong width"
        );
        assert!(!ART.contains('\t') && !ART.contains('\x1b'));
        assert!(width() <= 80);
        assert!(fits(80));
        assert!(!fits(20));
    }
}
