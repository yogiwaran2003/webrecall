# Channels

`tokio::sync::mpsc` provides multi-producer, single-consumer channels for message passing
between tasks. A bounded channel has a fixed capacity: when it is full, `send().await`
waits, which applies backpressure upstream.
