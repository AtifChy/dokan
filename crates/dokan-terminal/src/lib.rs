//! Terminal presentation for dokan command workflows.

mod progress;

pub use indicatif::style::TemplateError as ProgressError;
pub use progress::{
    BatchAction, BucketChange, Outcome, Progress, ProgressWriter, Session, batch_wording,
    update_wording,
};
