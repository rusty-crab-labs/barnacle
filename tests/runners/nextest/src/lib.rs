#[cfg(test)]
mod tests {
    #[test]
    fn passes() {}

    // nextest runs each attempt in a new process, so the first attempt
    // leaves a file behind.
    #[test]
    fn fails_once_then_passes() {
        let marker = std::env::var("RETRY_MARKER").unwrap();
        if std::fs::metadata(&marker).is_err() {
            std::fs::write(&marker, "").unwrap();
            panic!("first attempt fails");
        }
    }

    #[test]
    fn always_fails() {
        assert_eq!(1, 2);
    }
}
