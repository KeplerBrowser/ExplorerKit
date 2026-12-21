//! The desktop adapters evaluate this expression only in a private, main-frame world.

use crate::FindError;
use explorerkit_embedder::find_session::Operation;

pub(super) fn script(operation: Operation) -> String {
    let (method, argument) = match operation {
        Operation::Prepare(query) => ("prepare", serde_json::Value::String(query)),
        Operation::Reveal(index) => ("reveal", index.into()),
        Operation::Clear => ("clear", serde_json::Value::Null),
    };
    format!("({})('{method}',{argument})", include_str!("find.js"))
}

pub(super) fn result(value: i64) -> Result<u32, FindError> {
    match value {
        -1 => Err(FindError::Unsupported),
        -2 => Err(FindError::Invalidated),
        _ => value.try_into().map_err(|_| FindError::Failed),
    }
}

pub(super) fn navigates(command: &crate::webview::WebViewCommand) -> bool {
    use crate::webview::WebViewCommand::*;
    matches!(command, LoadUrl(_) | Reload | GoBack | GoForward)
}
