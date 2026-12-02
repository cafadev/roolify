//! The panel's template engine, shared rather than copied.
//!
//! Loco's `TeraView` holds its `Tera` by value, and axum clones a layer's
//! value into every route, and the extractor clones it again on every
//! request: each clone copies every parsed template. Behind an `Arc` there
//! is one copy, and a clone is a pointer.

use std::sync::Arc;

use loco_rs::{
    controller::views::{engines::TeraView, ViewRenderer},
    Result,
};
use serde::Serialize;

#[derive(Clone)]
pub struct Views(pub Arc<TeraView>);

impl ViewRenderer for Views {
    fn render<S: Serialize>(&self, key: &str, data: S) -> Result<String> {
        self.0.render(key, data)
    }
}
