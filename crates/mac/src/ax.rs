//! A small safe layer over the Accessibility C API (`AXUIElement`).
//!
//! Every element gets a messaging timeout, so an application that hangs costs at most
//! [`TIMEOUT_SECONDS`] per request instead of the system's default of several seconds. Elements
//! stay on the thread that made them (they are not `Send`); using the API from several threads at
//! once, each with its own elements, is fine.
//!
//! Sauron's own windows can be asked without the Accessibility permission. But macOS doesn't send
//! a request to one's own process anywhere: AppKit answers it on the calling thread, and crashes
//! when that isn't the main thread. Such requests are therefore passed to the main thread here
//! ([`Element::request`]), so that callers needn't care.

use std::ptr::NonNull;
use std::time::Duration;

use objc2_application_services::{AXError, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFData, CFNumber, CFRetained, CFString, CFType, CGPoint, CGSize, ConcreteType, Type,
};

use crate::dynamic::optional_function;
use crate::process::own_pid;
use crate::{Error, Result, main_thread, permissions};

/// How long one request to another application may take.
const TIMEOUT_SECONDS: f32 = 0.5;
/// The same for requests to Sauron itself.
const OWN_TIMEOUT: Duration = Duration::from_millis(500);

pub(crate) const CLOSE_BUTTON: &str = "AXCloseButton";
pub(crate) const ENHANCED_USER_INTERFACE: &str = "AXEnhancedUserInterface";
pub(crate) const FOCUSED_APPLICATION: &str = "AXFocusedApplication";
pub(crate) const FOCUSED_ELEMENT: &str = "AXFocusedUIElement";
pub(crate) const FOCUSED_WINDOW: &str = "AXFocusedWindow";
pub(crate) const FRONTMOST: &str = "AXFrontmost";
pub(crate) const FULL_SCREEN: &str = "AXFullScreen";
pub(crate) const MAIN: &str = "AXMain";
pub(crate) const MAIN_WINDOW: &str = "AXMainWindow";
pub(crate) const MINIMIZED: &str = "AXMinimized";
pub(crate) const POSITION: &str = "AXPosition";
pub(crate) const ROLE: &str = "AXRole";
pub(crate) const SELECTED_TEXT: &str = "AXSelectedText";
pub(crate) const SELECTED_TEXT_RANGE: &str = "AXSelectedTextMarkerRange";
pub(crate) const SIZE: &str = "AXSize";
pub(crate) const STRING_FOR_TEXT_RANGE: &str = "AXStringForTextMarkerRange";
pub(crate) const SUBROLE: &str = "AXSubrole";
pub(crate) const TITLE: &str = "AXTitle";
pub(crate) const WINDOWS: &str = "AXWindows";
pub(crate) const ZOOM_BUTTON: &str = "AXZoomButton";

pub(crate) const PRESS: &str = "AXPress";
pub(crate) const RAISE: &str = "AXRaise";

pub(crate) const WINDOW_ROLE: &str = "AXWindow";
pub(crate) const SECURE_FIELD_SUBROLE: &str = "AXSecureTextField";

optional_function! {
    /// `AXError _AXUIElementGetWindow(AXUIElementRef, CGWindowID *)`: private, in every macOS
    /// since 10.6 and what every window manager uses; the only link between the two window worlds.
    get_window = c"_AXUIElementGetWindow" as unsafe extern "C" fn(&AXUIElement, *mut u32) -> i32
}
optional_function! {
    /// `AXUIElementRef _AXUIElementCreateWithRemoteToken(CFDataRef)`: private, returns a new
    /// (owned) element or null.
    create_with_token = c"_AXUIElementCreateWithRemoteToken" as unsafe extern "C" fn(&CFData) -> Option<NonNull<AXUIElement>>
}

/// An element of some application's user interface.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Element {
    raw: CFRetained<AXUIElement>,
    /// Whether it belongs to this process.
    own: bool,
}

/// What a request to our own process takes to the main thread and brings back.
struct Handed<T>(T);

// SAFETY: private, and only used in `Element::request` for elements, attribute values and results
// made of them. These are immutable CoreFoundation objects, whose reference counts are atomic; the
// sending thread waits for the answer or gives up its copy.
unsafe impl<T> Send for Handed<T> {}

impl<T> Handed<T> {
    /// A method, so that closures capture the whole wrapper and not the field.
    fn take(self) -> T {
        self.0
    }
}

/// Fails with [`Error::NotTrusted`] unless elements of this process may be used.
pub(crate) fn require_access(pid: i32) -> Result<()> {
    if pid == own_pid() || permissions::accessibility() { Ok(()) } else { Err(Error::NotTrusted) }
}

/// Maps the API's status codes to our errors.
fn check(status: AXError) -> Result<()> {
    Err(match status {
        AXError::Success => return Ok(()),
        AXError::APIDisabled => Error::NotTrusted,
        // The window was closed or the app quit.
        AXError::InvalidUIElement => Error::NotFound,
        // Also what a timed-out request returns.
        AXError::CannotComplete => Error::Timeout,
        AXError::AttributeUnsupported | AXError::ActionUnsupported | AXError::NotImplemented | AXError::NoValue => {
            Error::NotSupported("this window doesn't support that")
        }
        other => Error::Ax(other.0),
    })
}

impl Element {
    fn new(raw: CFRetained<AXUIElement>) -> Self {
        // SAFETY: a valid element. The call only fails for invalid arguments.
        let _ = unsafe { raw.set_messaging_timeout(TIMEOUT_SECONDS) };
        let mut pid = 0;
        // SAFETY: `pid` is a valid place for the result. The element knows it, nobody is asked.
        let known = unsafe { raw.pid(NonNull::from(&mut pid)) } == AXError::Success;
        Self { raw, own: known && pid == own_pid() }
    }

    /// Makes a request, on the main thread if the element belongs to this process.
    fn request<R: 'static>(
        &self,
        value: Option<&CFType>,
        f: impl FnOnce(&AXUIElement, Option<&CFType>) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        if !self.own || main_thread::is_main() {
            return f(&self.raw, value);
        }
        let handed = Handed((self.raw.clone(), value.map(|v| v.retain())));
        let answer = main_thread::call_on_main(OWN_TIMEOUT, move || {
            let (element, value) = handed.take();
            Handed(f(&element, value.as_deref()))
        });
        answer.map_or(Err(Error::Timeout), Handed::take)
    }

    /// The application with this process id (which must be positive).
    pub fn application(pid: i32) -> Self {
        // SAFETY: any process id is accepted; requests to a missing process fail later.
        Self::new(unsafe { AXUIElement::new_application(pid) })
    }

    /// The element that stands for the whole system.
    pub fn system_wide() -> Self {
        // SAFETY: no preconditions.
        let element = unsafe { AXUIElement::new_system_wide() };
        // Not through `new`: a timeout on this element would apply to the whole process.
        Self { raw: element, own: false }
    }

    /// The element with the given number inside an application. Applications number the elements
    /// they hand out from 1; the token is what the system itself sends between processes.
    pub fn from_number(pid: i32, number: u64) -> Option<Self> {
        let create = create_with_token()?;
        let token = CFData::from_bytes(&remote_token(pid, number));
        // SAFETY: the function takes a CFData and follows the Create rule.
        let element = unsafe { create(&token).map(|e| CFRetained::from_raw(e)) }?;
        Some(Self::new(element))
    }

    pub fn attribute(&self, name: &'static str) -> Result<CFRetained<CFType>> {
        self.request(None, move |element, _| {
            let mut value: *const CFType = std::ptr::null();
            // SAFETY: `value` is a valid place for the result.
            check(unsafe {
                element.copy_attribute_value(&CFString::from_static_str(name), NonNull::from(&mut value))
            })?;
            take(value)
        })
    }

    /// An attribute that takes a parameter.
    pub fn attribute_for(&self, name: &'static str, parameter: &CFType) -> Result<CFRetained<CFType>> {
        self.request(Some(parameter), move |element, parameter| {
            let mut value: *const CFType = std::ptr::null();
            // SAFETY: as above; an unsuitable parameter only yields an error.
            check(unsafe {
                element.copy_parameterized_attribute_value(
                    &CFString::from_static_str(name),
                    parameter.ok_or(NO_VALUE)?,
                    NonNull::from(&mut value),
                )
            })?;
            take(value)
        })
    }

    fn typed<T: ConcreteType>(&self, name: &'static str) -> Result<CFRetained<T>> {
        self.attribute(name)?.downcast::<T>().map_err(|_| Error::NotSupported("the application gave an odd answer"))
    }

    pub fn string(&self, name: &'static str) -> Result<String> {
        Ok(self.typed::<CFString>(name)?.to_string())
    }

    pub fn bool(&self, name: &'static str) -> Result<bool> {
        let value = self.attribute(name)?;
        if let Some(b) = value.downcast_ref::<CFBoolean>() {
            return Ok(b.as_bool());
        }
        // A few toolkits answer with 0 or 1.
        value
            .downcast_ref::<CFNumber>()
            .and_then(|n| n.as_i64())
            .map(|n| n != 0)
            .ok_or(Error::NotSupported("the application gave an odd answer"))
    }

    pub fn element(&self, name: &'static str) -> Result<Element> {
        Ok(Self::new(self.typed::<AXUIElement>(name)?))
    }

    pub fn elements(&self, name: &'static str) -> Result<Vec<Element>> {
        let array = self.typed::<CFArray>(name)?;
        // SAFETY: attribute arrays hold CF objects.
        let array = unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(array) };
        Ok(array.iter().filter_map(|e| e.downcast::<AXUIElement>().ok()).map(Self::new).collect())
    }

    pub fn point(&self, name: &'static str) -> Result<CGPoint> {
        self.value(name, AXValueType::CGPoint, CGPoint { x: 0.0, y: 0.0 })
    }

    pub fn size(&self, name: &'static str) -> Result<CGSize> {
        self.value(name, AXValueType::CGSize, CGSize { width: 0.0, height: 0.0 })
    }

    /// Reads a structure wrapped in an `AXValue`. `T` must be the structure `kind` stands for.
    fn value<T: Copy>(&self, name: &'static str, kind: AXValueType, mut out: T) -> Result<T> {
        let value = self.typed::<AXValue>(name)?;
        // SAFETY: `out` is a `T`, which is what `kind` describes (both callers are above); the
        // call checks that the value really has that kind before writing.
        if unsafe { value.value(kind, NonNull::from(&mut out).cast()) } {
            Ok(out)
        } else {
            Err(Error::NotSupported("the application gave an odd answer"))
        }
    }

    fn set(&self, name: &'static str, value: &CFType) -> Result<()> {
        self.request(Some(value), move |element, value| {
            // SAFETY: plain call; a value of the wrong type only yields an error.
            check(unsafe { element.set_attribute_value(&CFString::from_static_str(name), value.ok_or(NO_VALUE)?) })
        })
    }

    pub fn set_bool(&self, name: &'static str, value: bool) -> Result<()> {
        self.set(name, CFBoolean::new(value))
    }

    pub fn set_point(&self, name: &'static str, mut value: CGPoint) -> Result<()> {
        // SAFETY: the pointer is to a CGPoint, as the type says; the value is copied.
        let wrapped = unsafe { AXValue::new(AXValueType::CGPoint, NonNull::from(&mut value).cast()) };
        self.set(name, wrapped.ok_or(Error::Ax(AXError::Failure.0))?.as_ref())
    }

    pub fn set_size(&self, name: &'static str, mut value: CGSize) -> Result<()> {
        // SAFETY: the pointer is to a CGSize, as the type says; the value is copied.
        let wrapped = unsafe { AXValue::new(AXValueType::CGSize, NonNull::from(&mut value).cast()) };
        self.set(name, wrapped.ok_or(Error::Ax(AXError::Failure.0))?.as_ref())
    }

    pub fn is_settable(&self, name: &'static str) -> Result<bool> {
        self.request(None, move |element, _| {
            let mut settable = 0u8;
            // SAFETY: `settable` is a valid place for the result.
            check(unsafe {
                element.is_attribute_settable(&CFString::from_static_str(name), NonNull::from(&mut settable))
            })?;
            Ok(settable != 0)
        })
    }

    pub fn perform(&self, action: &'static str) -> Result<()> {
        self.request(None, move |element, _| {
            // SAFETY: plain call; unknown actions only yield an error.
            check(unsafe { element.perform_action(&CFString::from_static_str(action)) })
        })
    }

    pub fn pid(&self) -> Result<i32> {
        let mut pid = 0;
        // SAFETY: `pid` is a valid place for the result.
        check(unsafe { self.raw.pid(NonNull::from(&mut pid)) })?;
        Ok(pid)
    }

    /// The `CGWindowID` of the window this element is or is in. `None` if the application doesn't
    /// say, or if macOS dropped the private function behind it.
    pub fn window_id(&self) -> Option<u32> {
        let get_window = get_window()?;
        self.request(None, move |element, _| {
            let mut id = 0u32;
            // SAFETY: a valid element, and a valid place for the result.
            let status = unsafe { get_window(element, &raw mut id) };
            Ok((status == 0 && id != 0).then_some(id))
        })
        .ok()
        .flatten()
    }
}

/// Can't happen: the requests that need a value pass one.
const NO_VALUE: Error = Error::Ax(AXError::IllegalArgument.0);

/// Takes ownership of a value returned by a `Copy…` function.
fn take(value: *const CFType) -> Result<CFRetained<CFType>> {
    let value = NonNull::new(value.cast_mut()).ok_or(Error::NotSupported("this window doesn't support that"))?;
    // SAFETY: the Copy rule: the caller owns the returned reference.
    Ok(unsafe { CFRetained::from_raw(value) })
}

/// Process id, zero, the constant `coco`, element number.
fn remote_token(pid: i32, number: u64) -> [u8; 20] {
    let mut token = [0u8; 20];
    token[0..4].copy_from_slice(&pid.to_ne_bytes());
    token[8..12].copy_from_slice(&0x636f_636f_i32.to_ne_bytes());
    token[12..20].copy_from_slice(&number.to_ne_bytes());
    token
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_become_errors() {
        assert_eq!(check(AXError::Success), Ok(()));
        assert_eq!(check(AXError::APIDisabled), Err(Error::NotTrusted));
        assert_eq!(check(AXError::InvalidUIElement), Err(Error::NotFound));
        assert_eq!(check(AXError::CannotComplete), Err(Error::Timeout));
        for status in [AXError::AttributeUnsupported, AXError::ActionUnsupported, AXError::NoValue] {
            assert!(matches!(check(status), Err(Error::NotSupported(_))));
        }
        assert_eq!(check(AXError::Failure), Err(Error::Ax(-25200)));
    }

    #[test]
    fn private_functions_are_still_there() {
        // Not required (there are fallbacks), but worth knowing when a macOS version drops them.
        assert!(get_window().is_some());
        assert!(create_with_token().is_some());
    }

    #[test]
    fn token_layout() {
        let token = remote_token(0x0102_0304, 9);
        assert_eq!(&token[0..4], &0x0102_0304_i32.to_ne_bytes());
        assert_eq!(&token[4..8], &[0; 4]);
        assert_eq!(&token[8..12], b"ococ", "`coco`, little-endian");
        assert_eq!(&token[12..], &9u64.to_ne_bytes());
    }

    #[test]
    fn a_missing_process_gives_an_error_not_a_hang() {
        let app = Element::application(i32::MAX - 1);
        assert!(app.elements(WINDOWS).is_err());
        assert_eq!(app.window_id(), None);
    }

    #[test]
    fn retained_elements_compare_by_identity_of_what_they_describe() {
        assert_eq!(Element::application(1), Element::application(1));
        assert_ne!(Element::application(1), Element::application(2));
    }
}
