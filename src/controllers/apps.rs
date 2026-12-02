//! App pages. Task 9 fills these in.

use loco_rs::prelude::*;

async fn index() -> Result<Response> {
    format::text("apps")
}

pub fn routes() -> Routes {
    Routes::new().add("/apps", get(index))
}
