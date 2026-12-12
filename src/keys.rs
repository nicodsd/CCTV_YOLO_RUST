//! Atajos de teclado del panel, todos en un solo lugar.
//!
//! Hay tres contextos (`key_context`):
//! - `TextInput`: lo pone el campo de texto (`text_input.rs`).
//! - `Panel`: lo pone la ventana principal.
//! - `Modal`: lo pone un cartel que tapa el resto (diálogos, avisos).
//!
//! Un atajo con contexto solo responde si el elemento con foco, o uno de sus
//! padres, tiene ese `key_context`. Un atajo con `None` vale en toda la
//! ventana, pero siempre pierde contra uno con contexto.
//!
//! Para revisar si otro contexto o un `.capture_action(...)` bloquea un atajo:
//! 1. Se buscan los atajos de una acción con
//!    `Keymap::new(bindings).bindings_for_action(&Accion)`.
//! 2. Un `.capture_action(A)` en un padre corre antes que el hijo con foco.
//!    GPUI corta la propagación por defecto: si el padre no llama a
//!    `cx.propagate()`, el atajo nunca llega al hijo.
//! 3. Un `.capture_key_down(...)` en un padre también se ejecuta primero y
//!    puede quedarse con la tecla antes del reparto normal.
//! 4. Si un elemento padre y uno hijo tienen atajos para la misma tecla, gana
//!    el contexto más profundo; los dos `.on_action` pueden no ejecutarse.

use gpui::{actions, App, KeyBinding};

use crate::text_input;

pub const CTX_TEXT: &str = "TextInput";
pub const CTX_PANEL: &str = "Panel";
pub const CTX_MODAL: &str = "Modal";

actions!(
    keys,
    [
        // Foco y navegación.
        FocusNext,
        FocusPrev,
        CloseModal,
        Confirm,
        // Aplicación.
        Save,
        Find,
        Help
    ]
);

/// Atajo principal: `ctrl-` en Windows y Linux, `cmd-` en macOS.
/// Se registran los dos; el que no existe en el sistema nunca se activa.
macro_rules! primary {
    ($out:expr, $key:literal, $action:expr, $ctx:expr) => {{
        $out.push(KeyBinding::new(concat!("ctrl-", $key), $action.clone(), $ctx));
        $out.push(KeyBinding::new(concat!("cmd-", $key), $action, $ctx));
    }};
}

/// Registra toda la base de atajos. Se llama una vez, al crear la ventana.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(text_bindings());
    cx.bind_keys(nav_bindings());
    cx.bind_keys(app_bindings());
}

/// Edición de texto. Solo responde dentro de un campo con foco.
pub fn text_bindings() -> Vec<KeyBinding> {
    let ctx = Some(CTX_TEXT);
    let mut k = Vec::new();

    // Borrar.
    k.push(KeyBinding::new("backspace", text_input::Backspace, ctx));
    k.push(KeyBinding::new("delete", text_input::Delete, ctx));
    k.push(KeyBinding::new("ctrl-backspace", text_input::DeleteWordBackward, ctx));
    k.push(KeyBinding::new("alt-backspace", text_input::DeleteWordBackward, ctx));
    k.push(KeyBinding::new("ctrl-delete", text_input::DeleteWordForward, ctx));
    k.push(KeyBinding::new("alt-delete", text_input::DeleteWordForward, ctx));

    // Mover el cursor.
    k.push(KeyBinding::new("left", text_input::Left, ctx));
    k.push(KeyBinding::new("right", text_input::Right, ctx));
    k.push(KeyBinding::new("ctrl-left", text_input::WordLeft, ctx));
    k.push(KeyBinding::new("alt-left", text_input::WordLeft, ctx));
    k.push(KeyBinding::new("ctrl-right", text_input::WordRight, ctx));
    k.push(KeyBinding::new("alt-right", text_input::WordRight, ctx));
    k.push(KeyBinding::new("home", text_input::Home, ctx));
    k.push(KeyBinding::new("end", text_input::End, ctx));

    // Seleccionar.
    k.push(KeyBinding::new("shift-left", text_input::SelectLeft, ctx));
    k.push(KeyBinding::new("shift-right", text_input::SelectRight, ctx));
    k.push(KeyBinding::new("ctrl-shift-left", text_input::SelectWordLeft, ctx));
    k.push(KeyBinding::new("alt-shift-left", text_input::SelectWordLeft, ctx));
    k.push(KeyBinding::new("ctrl-shift-right", text_input::SelectWordRight, ctx));
    k.push(KeyBinding::new("alt-shift-right", text_input::SelectWordRight, ctx));

    // Portapapeles y deshacer.
    primary!(k, "a", text_input::SelectAll, ctx);
    primary!(k, "c", text_input::Copy, ctx);
    primary!(k, "x", text_input::Cut, ctx);
    primary!(k, "v", text_input::Paste, ctx);
    primary!(k, "z", text_input::Undo, ctx);
    primary!(k, "shift-z", text_input::Redo, ctx);

    k
}

/// Foco y navegación. Valen en toda la ventana.
pub fn nav_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("shift-tab", FocusPrev, None),
        KeyBinding::new("escape", CloseModal, None),
        KeyBinding::new("enter", Confirm, Some(CTX_MODAL)),
    ]
}

/// Atajos de la aplicación. Solo responde dentro del panel.
pub fn app_bindings() -> Vec<KeyBinding> {
    let ctx = Some(CTX_PANEL);
    let mut k = Vec::new();
    primary!(k, "s", Save, ctx);
    primary!(k, "f", Find, ctx);
    k.push(KeyBinding::new("f1", Help, ctx));
    k
}
