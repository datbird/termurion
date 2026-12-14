#![allow(non_camel_case_types, dead_code)]

use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void};

pub type gboolean = c_int;
pub type gpointer = *mut c_void;
pub type gconstpointer = *const c_void;
pub type GType = usize;

pub const FALSE: gboolean = 0;
pub const TRUE: gboolean = 1;
pub const G_TYPE_NONE: GType = 1 << 2;
pub const G_PRIORITY_DEFAULT: c_int = 0;

#[repr(C)]
pub struct GObject {
    _private: [u8; 0],
}

#[repr(C)]
pub struct GVariant {
    _private: [u8; 0],
}

#[repr(C)]
pub struct GVariantType {
    _private: [u8; 0],
}

#[repr(C)]
pub struct GBytes {
    _private: [u8; 0],
}

#[repr(C)]
pub struct GPtrArray {
    pub pdata: *mut gpointer,
    pub len: c_uint,
}

#[repr(C)]
pub struct GCancellable {
    _private: [u8; 0],
}

#[repr(C)]
pub struct GAsyncResult {
    _private: [u8; 0],
}

#[repr(C)]
pub struct WebKitWebExtension {
    _private: [u8; 0],
}

#[repr(C)]
pub struct WebKitWebPage {
    _private: [u8; 0],
}

#[repr(C)]
pub struct WebKitFrame {
    _private: [u8; 0],
}

#[repr(C)]
pub struct WebKitScriptWorld {
    _private: [u8; 0],
}

#[repr(C)]
pub struct WebKitUserMessage {
    _private: [u8; 0],
}

#[repr(C)]
pub struct JSCContext {
    _private: [u8; 0],
}

#[repr(C)]
pub struct JSCValue {
    _private: [u8; 0],
}

#[repr(C)]
pub struct JSCException {
    _private: [u8; 0],
}

#[repr(C)]
pub struct JSCClass {
    _private: [u8; 0],
}

pub const JSC_TYPED_ARRAY_UINT8: c_int = 5;

pub type GCallback = Option<unsafe extern "C" fn()>;
pub type GDestroyNotify = Option<unsafe extern "C" fn(data: gpointer)>;
pub type GClosureNotify = Option<unsafe extern "C" fn(data: gpointer, closure: *mut c_void)>;
pub type GWeakNotify = Option<unsafe extern "C" fn(data: gpointer, where_the_object_was: *mut GObject)>;
pub type GSourceFunc = Option<unsafe extern "C" fn(user_data: gpointer) -> gboolean>;
pub type GAsyncReadyCallback =
    Option<unsafe extern "C" fn(source_object: *mut GObject, res: *mut GAsyncResult, user_data: gpointer)>;

#[link(name = "webkit2gtk-4.1")]
#[link(name = "javascriptcoregtk-4.1")]
#[link(name = "gobject-2.0")]
#[link(name = "glib-2.0")]
unsafe extern "C" {
    // GLib / GObject
    pub fn g_free(mem: gpointer);
    pub fn g_strfreev(str_array: *mut *mut c_char);
    pub fn g_object_ref(object: gpointer) -> gpointer;
    pub fn g_object_unref(object: gpointer);
    pub fn g_object_weak_ref(object: *mut GObject, notify: GWeakNotify, data: gpointer);
    pub fn g_object_weak_unref(object: *mut GObject, notify: GWeakNotify, data: gpointer);
    pub fn g_signal_connect_data(
        instance: gpointer,
        detailed_signal: *const c_char,
        c_handler: GCallback,
        data: gpointer,
        destroy_data: GClosureNotify,
        connect_flags: c_int,
    ) -> c_ulong;
    pub fn g_timeout_add_seconds_full(
        priority: c_int,
        interval: c_uint,
        function: GSourceFunc,
        data: gpointer,
        notify: GDestroyNotify,
    ) -> c_uint;
    pub fn g_source_remove(tag: c_uint) -> gboolean;
    pub fn g_bytes_get_data(bytes: *mut GBytes, size: *mut usize) -> gconstpointer;
    pub fn g_bytes_unref(bytes: *mut GBytes);
    pub fn g_variant_get_type_string(value: *const GVariant) -> *const c_char;
    pub fn g_variant_n_children(value: *const GVariant) -> usize;
    pub fn g_variant_get_child_value(value: *const GVariant, index: usize) -> *mut GVariant;
    pub fn g_variant_get_fixed_array(
        value: *const GVariant,
        n_elements: *mut usize,
        element_size: usize,
    ) -> gconstpointer;
    pub fn g_variant_get_string(value: *const GVariant, length: *mut usize) -> *const c_char;
    pub fn g_variant_new_fixed_array(
        element_type: *const GVariantType,
        elements: gconstpointer,
        n_elements: usize,
        element_size: usize,
    ) -> *mut GVariant;
    pub fn g_variant_new_string(string: *const c_char) -> *mut GVariant;
    pub fn g_variant_new_tuple(children: *const *mut GVariant, n_children: usize) -> *mut GVariant;
    pub fn g_variant_unref(value: *mut GVariant);

    // WebKit2 Web Extension
    pub fn webkit_web_extension_get_page(
        extension: *mut WebKitWebExtension,
        page_id: u64,
    ) -> *mut WebKitWebPage;
    pub fn webkit_web_page_get_id(web_page: *mut WebKitWebPage) -> u64;
    pub fn webkit_web_page_get_uri(web_page: *mut WebKitWebPage) -> *const c_char;
    pub fn webkit_web_page_get_main_frame(web_page: *mut WebKitWebPage) -> *mut WebKitFrame;
    pub fn webkit_web_page_send_message_to_view(
        web_page: *mut WebKitWebPage,
        message: *mut WebKitUserMessage,
        cancellable: *mut GCancellable,
        callback: GAsyncReadyCallback,
        user_data: gpointer,
    );
    pub fn webkit_script_world_get_default() -> *mut WebKitScriptWorld;
    pub fn webkit_script_world_new_with_name(name: *const c_char) -> *mut WebKitScriptWorld;
    pub fn webkit_frame_get_id(frame: *mut WebKitFrame) -> u64;
    pub fn webkit_frame_is_main_frame(frame: *mut WebKitFrame) -> gboolean;
    pub fn webkit_frame_get_uri(frame: *mut WebKitFrame) -> *const c_char;
    pub fn webkit_frame_get_js_context(frame: *mut WebKitFrame) -> *mut JSCContext;
    pub fn webkit_frame_get_js_context_for_script_world(
        frame: *mut WebKitFrame,
        world: *mut WebKitScriptWorld,
    ) -> *mut JSCContext;
    pub fn webkit_user_message_new(
        name: *const c_char,
        parameters: *mut GVariant,
    ) -> *mut WebKitUserMessage;
    pub fn webkit_user_message_get_name(message: *mut WebKitUserMessage) -> *const c_char;
    pub fn webkit_user_message_get_parameters(message: *mut WebKitUserMessage) -> *mut GVariant;
    pub fn webkit_user_message_send_reply(
        message: *mut WebKitUserMessage,
        reply: *mut WebKitUserMessage,
    );

    // JavaScriptCore
    pub fn jsc_context_get_exception(context: *mut JSCContext) -> *mut JSCException;
    pub fn jsc_context_clear_exception(context: *mut JSCContext);
    pub fn jsc_context_evaluate(
        context: *mut JSCContext,
        code: *const c_char,
        length: isize,
    ) -> *mut JSCValue;
    pub fn jsc_context_get_global_object(context: *mut JSCContext) -> *mut JSCValue;
    pub fn jsc_context_set_value(
        context: *mut JSCContext,
        name: *const c_char,
        value: *mut JSCValue,
    );
    pub fn jsc_exception_to_string(exception: *mut JSCException) -> *mut c_char;
    pub fn jsc_value_get_type() -> GType;
    pub fn jsc_value_get_context(value: *mut JSCValue) -> *mut JSCContext;
    pub fn jsc_value_new_undefined(context: *mut JSCContext) -> *mut JSCValue;
    pub fn jsc_value_new_object(
        context: *mut JSCContext,
        instance: gpointer,
        jsc_class: *mut JSCClass,
    ) -> *mut JSCValue;
    pub fn jsc_value_new_function_variadic(
        context: *mut JSCContext,
        name: *const c_char,
        callback: GCallback,
        user_data: gpointer,
        destroy_notify: GDestroyNotify,
        return_type: GType,
    ) -> *mut JSCValue;
    pub fn jsc_value_is_undefined(value: *mut JSCValue) -> gboolean;
    pub fn jsc_value_is_null(value: *mut JSCValue) -> gboolean;
    pub fn jsc_value_is_boolean(value: *mut JSCValue) -> gboolean;
    pub fn jsc_value_to_boolean(value: *mut JSCValue) -> gboolean;
    pub fn jsc_value_is_number(value: *mut JSCValue) -> gboolean;
    pub fn jsc_value_to_double(value: *mut JSCValue) -> f64;
    pub fn jsc_value_is_string(value: *mut JSCValue) -> gboolean;
    pub fn jsc_value_to_string_as_bytes(value: *mut JSCValue) -> *mut GBytes;
    pub fn jsc_value_is_array(value: *mut JSCValue) -> gboolean;
    pub fn jsc_value_is_object(value: *mut JSCValue) -> gboolean;
    pub fn jsc_value_is_function(value: *mut JSCValue) -> gboolean;
    pub fn jsc_value_is_typed_array(value: *mut JSCValue) -> gboolean;
    pub fn jsc_value_typed_array_get_type(value: *mut JSCValue) -> c_int;
    pub fn jsc_value_typed_array_get_data(value: *mut JSCValue, length: *mut usize) -> gpointer;
    pub fn jsc_value_object_is_instance_of(
        value: *mut JSCValue,
        name: *const c_char,
    ) -> gboolean;
    pub fn jsc_value_object_get_property(
        value: *mut JSCValue,
        name: *const c_char,
    ) -> *mut JSCValue;
    pub fn jsc_value_object_set_property(
        value: *mut JSCValue,
        name: *const c_char,
        property: *mut JSCValue,
    );
    pub fn jsc_value_object_get_property_at_index(
        value: *mut JSCValue,
        index: c_uint,
    ) -> *mut JSCValue;
    pub fn jsc_value_object_has_property(
        value: *mut JSCValue,
        name: *const c_char,
    ) -> gboolean;
    pub fn jsc_value_object_enumerate_properties(value: *mut JSCValue) -> *mut *mut c_char;
    pub fn jsc_value_object_invoke_methodv(
        value: *mut JSCValue,
        name: *const c_char,
        n_parameters: c_uint,
        parameters: *mut *mut JSCValue,
    ) -> *mut JSCValue;
}
