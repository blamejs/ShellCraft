mod conflict;
mod diff3;
mod hostile;
mod layout;
mod markers;
mod write;

use craft_layered_file::{CommentSyntax, DeviceId, Markers};

#[cfg(test)]
pub fn device(id: &str) -> DeviceId {
    DeviceId::parse(id).unwrap()
}

#[cfg(test)]
pub fn md() -> Markers {
    Markers::new("app", CommentSyntax::Html).unwrap()
}

#[cfg(test)]
pub fn hash() -> Markers {
    Markers::new("app", CommentSyntax::Hash).unwrap()
}
