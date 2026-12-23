//! Terminal presentation for dokan command workflows.

mod progress;

pub use indicatif::style::TemplateError as ProgressError;
pub use progress::{
    BatchAction, BucketChange, Outcome, Progress, ProgressWriter, ResultRow, Session,
    batch_wording, cache_rm_detail, cache_rm_plain, cleanup_wording, size_text, update_wording,
};
