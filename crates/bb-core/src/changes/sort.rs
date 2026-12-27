use std::cmp::Ordering;

fn compare_names_bytes(
    left_bytes: &[u8],
    right_bytes: &[u8],
    left_orig: &str,
    right_orig: &str,
) -> Ordering {
    let same_kind = |x: &u8, y: &u8| x.is_ascii_digit() == y.is_ascii_digit();
    let mut left_runs = left_bytes.chunk_by(same_kind);
    let mut right_runs = right_bytes.chunk_by(same_kind);
    loop {
        match (left_runs.next(), right_runs.next()) {
            (Some(x), Some(y)) => {
                let order = if x[0].is_ascii_digit() && y[0].is_ascii_digit() {
                    let x_value = &x[x.iter().take_while(|digit| **digit == b'0').count()..];
                    let y_value = &y[y.iter().take_while(|digit| **digit == b'0').count()..];
                    x_value
                        .len()
                        .cmp(&y_value.len())
                        .then_with(|| x_value.cmp(y_value))
                        .then_with(|| x.len().cmp(&y.len()))
                } else {
                    x.iter()
                        .map(u8::to_ascii_lowercase)
                        .cmp(y.iter().map(u8::to_ascii_lowercase))
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
            (None, None) => return left_orig.cmp(right_orig),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
        }
    }
}

pub(crate) fn compare_names(left: &str, right: &str) -> Ordering {
    if left.is_ascii() && right.is_ascii() {
        return compare_names_bytes(left.as_bytes(), right.as_bytes(), left, right);
    }
    let left_lower = left.to_lowercase();
    let right_lower = right.to_lowercase();
    compare_names_bytes(left_lower.as_bytes(), right_lower.as_bytes(), left, right)
}

pub(crate) fn compare_paths(left: &str, right: &str) -> Ordering {
    let mut left = left.split('/').peekable();
    let mut right = right.split('/').peekable();
    while let (Some(x), Some(y)) = (left.next(), right.next()) {
        let order = left
            .peek()
            .is_some()
            .cmp(&right.peek().is_some())
            .then_with(|| compare_names(x, y));
        if order != Ordering::Equal {
            return order;
        }
    }
    Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_names_and_paths_order_naturally_and_files_before_dirs() {
        assert_eq!(compare_names("file2", "file10"), Ordering::Less);
        assert_eq!(
            compare_names(
                "n99999999999999999999999999999",
                "n100000000000000000000000000000"
            ),
            Ordering::Less
        );
        assert_eq!(compare_names("file1", "file01"), Ordering::Less);
        assert_eq!(compare_names("0", "00"), Ordering::Less);
        assert_eq!(compare_names("a", "B"), Ordering::Less);
        assert_eq!(compare_names("A", "a"), Ordering::Less);

        assert_eq!(compare_paths("a", "a/b"), Ordering::Less);
        assert_eq!(compare_paths("z.rs", "a/b.rs"), Ordering::Less);
        assert_eq!(compare_paths("a/b", "a/b"), Ordering::Equal);
    }
}
