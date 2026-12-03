//! Input facade exports.

pub use explorerkit_embedder::{
    HostInputEvent, ImeCompositionState, KeyboardInputEvent, KeyboardInputKey, KeyboardInputState,
    KeyboardKey, KeyboardNamedKey, PointerButton, PointerButtonAction, PointerInputEvent,
    PointerScrollMode, TouchEventKind,
};

/// A native keyboard event accepted by Servo, including modifier key transitions.
pub use explorerkit_embedder::KeyboardEvent;
