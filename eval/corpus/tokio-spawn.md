# Spawning tasks

Call `tokio::spawn` to start a new asynchronous task on the runtime. It returns a
`JoinHandle`; await the handle to get the task's output. Spawned futures must be `Send`
and `'static`.

## spawn_blocking

Blocking or compute-intensive code belongs in `tokio::task::spawn_blocking`. It runs the
closure on a dedicated thread pool, so the async worker threads keep polling other futures.
