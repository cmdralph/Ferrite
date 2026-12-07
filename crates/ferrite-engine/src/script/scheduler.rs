//! Running the event loop (HTML §8.1.7.3 "event loop processing model")
//! for a document's [`super::ScriptRuntime`]: the tasks, timers and
//! animation frame callbacks queued in its [`super::event_loop::EventLoop`],
//! driven by the engine's message loop and by GPUI frame callbacks.
