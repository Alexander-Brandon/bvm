//! Predictions: what a model is asked, what it answers, and how a server names these.

use std::sync::Arc;

/// What mmte asks: the text that goes between `before` and `after`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    /// The text before the cursor, never empty. Lines end in `\n`.
    pub before: String,
    pub after: String,
    /// `None` for a file without a name.
    pub path: Option<String>,
    /// mmte's name for the file's language.
    pub language: Option<String>,
    /// The file has more text on that side than was sent.
    pub cut_before: bool,
    pub cut_after: bool,
}

/// An answer, or the next piece of one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    /// Nothing more comes.
    pub done: bool,
}

/// Writes a request, given `[predict.settings]`.
pub type WriteFn = fn(&Request, &toml::Table) -> String;
/// Reads a line of an answer.
pub type ReadFn = fn(&str) -> Result<Reply, String>;

/// How a server names things in its JSON, like config.toml's `[predict.fields]`. A plugin
/// offers one in [`PluginSpec::formats`](crate::api::PluginSpec::formats), with only what
/// differs from [`Format::STANDARD`].
#[derive(Debug, Clone, Copy)]
pub struct Format {
    pub before: &'static str,
    pub after: &'static str,
    /// Where the file's path and language go, for a server that wants them.
    pub path: Option<&'static str>,
    pub language: Option<&'static str>,
    /// Where the text is, the first of these that an answer has. `choices.0.text` is the
    /// `text` of the first of `choices`.
    pub text: &'static [&'static str],
    /// What says that nothing more comes, by being `true` or a string.
    pub done: &'static [&'static str],
    /// Writes the whole request, with `[predict.settings]`, in place of the names above.
    pub write: Option<WriteFn>,
    /// Reads a line of the answer, in place of the names above.
    pub read: Option<ReadFn>,
}

impl Format {
    pub const STANDARD: Format = Format {
        before: "prompt",
        after: "suffix",
        path: None,
        language: None,
        text: &["response", "choices.0.text"],
        done: &["done", "choices.0.finish_reason"],
        write: None,
        read: None,
    };
}

/// Where a plugin sends what it predicts, from any thread.
#[derive(Clone)]
pub struct Answer(Arc<dyn Fn(Result<Reply, String>) -> bool + Send + Sync>);

impl Answer {
    pub fn new(send: impl Fn(Result<Reply, String>) -> bool + Send + Sync + 'static) -> Answer {
        Answer(Arc::new(send))
    }

    /// The next piece, or why there is none. `false` once it is no longer wanted, which
    /// is when to stop.
    pub fn send(&self, reply: Result<Reply, String>) -> bool {
        (self.0)(reply)
    }
}
