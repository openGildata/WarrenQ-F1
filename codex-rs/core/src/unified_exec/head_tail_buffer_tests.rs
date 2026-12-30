use super::HeadTailBuffer;
use super::OmittedBytesSink;
use codex_history::SpilledOutputRef;
use pretty_assertions::assert_eq;
use std::sync::Arc;
use std::sync::Mutex;

#[derive(Clone, Default)]
struct CollectingSink {
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl CollectingSink {
    fn collected(&self) -> Vec<u8> {
        self.bytes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl OmittedBytesSink for CollectingSink {
    fn write_omitted(&mut self, bytes: &[u8]) {
        self.bytes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(bytes);
    }

    fn finish(&mut self) -> Option<SpilledOutputRef> {
        None
    }
}

fn buffer_with_sink<const MAX_BYTES: usize>() -> (HeadTailBuffer<MAX_BYTES>, CollectingSink) {
    let sink = CollectingSink::default();
    let mut buffer = HeadTailBuffer::default();
    buffer.set_omitted_sink(Box::new(sink.clone()));
    (buffer, sink)
}

#[test]
fn keeps_prefix_and_suffix_when_over_budget() {
    let mut buf = HeadTailBuffer::<10>::default();

    buf.push_chunk(b"0123456789");
    assert_eq!(buf.omitted_bytes(), 0);

    // Exceeds max by 2; we should keep head+tail and omit the middle.
    buf.push_chunk(b"ab");
    assert!(buf.omitted_bytes() > 0);

    let rendered = String::from_utf8_lossy(&buf.to_bytes()).to_string();
    assert!(rendered.starts_with("01234"));
    assert!(rendered.ends_with("89ab"));
    assert_eq!(
        String::from_utf8_lossy(&buf.to_bytes_with_omission_marker()),
        "01234\n... 2 bytes omitted ...\n789ab"
    );
}

#[test]
fn max_bytes_zero_drops_everything() {
    let mut buf = HeadTailBuffer::<0>::default();
    buf.push_chunk(b"abc");

    assert_eq!(buf.retained_bytes(), 0);
    assert_eq!(buf.omitted_bytes(), 3);
    assert_eq!(buf.to_bytes(), b"");
}

#[test]
fn head_budget_zero_keeps_only_last_byte_in_tail() {
    let mut buf = HeadTailBuffer::<1>::default();
    buf.push_chunk(b"abc");

    assert_eq!(buf.retained_bytes(), 1);
    assert_eq!(buf.omitted_bytes(), 2);
    assert_eq!(buf.to_bytes(), b"c");
}

#[test]
fn chunk_larger_than_tail_budget_keeps_only_tail_end() {
    let mut buf = HeadTailBuffer::<10>::default();
    buf.push_chunk(b"0123456789");

    // Tail budget is 5 bytes. This chunk should replace the tail and keep only its last 5 bytes.
    buf.push_chunk(b"ABCDEFGHIJK");

    let out = String::from_utf8_lossy(&buf.to_bytes()).to_string();
    assert!(out.starts_with("01234"));
    assert!(out.ends_with("GHIJK"));
    assert!(buf.omitted_bytes() > 0);
}

#[test]
fn fills_head_then_tail_across_multiple_chunks() {
    let mut buf = HeadTailBuffer::<10>::default();

    // Fill the 5-byte head budget across multiple chunks.
    buf.push_chunk(b"01");
    buf.push_chunk(b"234");
    assert_eq!(buf.to_bytes(), b"01234");

    // Then fill the 5-byte tail budget.
    buf.push_chunk(b"567");
    buf.push_chunk(b"89");
    assert_eq!(buf.to_bytes(), b"0123456789");
    assert_eq!(buf.omitted_bytes(), 0);

    // One more byte causes the tail to drop its oldest byte.
    buf.push_chunk(b"a");
    assert_eq!(buf.to_bytes(), b"012346789a");
    assert_eq!(buf.omitted_bytes(), 1);
}

#[test]
fn sink_receives_drained_tail_bytes_in_order() {
    let (mut buf, sink) = buffer_with_sink::<10>();

    buf.push_chunk(b"0123456789");
    assert!(sink.collected().is_empty());

    buf.push_chunk(b"ab");
    assert_eq!(sink.collected(), b"56");
    assert_eq!(buf.to_bytes(), b"01234789ab");
    assert_eq!(buf.omitted_bytes(), 2);
}

#[test]
fn sink_receives_old_tail_then_skipped_incoming_bytes() {
    let (mut buf, sink) = buffer_with_sink::<10>();

    buf.push_chunk(b"0123456789");
    buf.push_chunk(b"ABCDEFGHIJK");

    // Old tail "56789" is displaced first, then the skipped chunk prefix.
    assert_eq!(sink.collected(), b"56789ABCDEF");
    assert_eq!(buf.to_bytes(), b"01234GHIJK");
}

#[test]
fn sink_receives_push_buffer_displacement() {
    let (mut dest, sink) = buffer_with_sink::<10>();
    dest.push_chunk(b"0123456789");

    let mut source = HeadTailBuffer::<10>::default();
    source.push_chunk(b"ABCDEFGHIJ");
    source.push_chunk(b"KL");

    dest.push_buffer(source);

    // Dest tail "56789" then the unused source-head overflow "ABCDE".
    assert_eq!(sink.collected(), b"56789ABCDE");
    assert_eq!(dest.to_bytes(), b"01234HIJKL");
}

#[test]
fn empty_and_tiny_chunks_have_bounded_metadata() {
    let mut buf = HeadTailBuffer::<10>::default();

    for byte in b"0123456789ab" {
        buf.push_chunk(&[]);
        buf.push_chunk(&[*byte]);
    }

    assert_eq!(buf.retained_bytes(), 10);
    assert_eq!(buf.omitted_bytes(), 2);
}
