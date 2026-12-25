//! Which comments go with a key when it is removed.

/// Start of the comments attached to what follows: those after the last blank line.
/// `skip` gives the length of the comment at the start of the text.
pub fn own(text: &str, skip: impl Fn(&str) -> usize) -> usize {
    let mut at = 0;
    let mut start = 0;
    loop {
        let rest = &text[at..];
        let blank = rest.len() - rest.trim_start().len();
        let mut breaks = rest[..blank].match_indices('\n');
        // At the start of a line, a single line break is already a blank line.
        let needed = if text[..at].is_empty() || text[..at].ends_with('\n') {
            1
        } else {
            2
        };
        if breaks.clone().count() >= needed {
            start = at + breaks.next_back().map_or(0, |(at, _)| at);
            if rest[..start - at].ends_with('\r') {
                start -= 1;
            }
        }
        at += blank;
        if at == text.len() {
            return start;
        }
        at += skip(&text[at..]).max(1);
    }
}

/// Length up to the end of the line, without the line break.
pub fn line(text: &str) -> usize {
    text.find(['\n', '\r']).unwrap_or(text.len())
}
