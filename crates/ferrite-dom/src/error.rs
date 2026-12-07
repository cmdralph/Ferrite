//! DOM errors: the DOMException names the DOM algorithms throw (WebIDL §2.8.1).
//!
//! The script bindings turn a [`DomError`] into a `DOMException` whose
//! `name` is [`DomError::name`], whose legacy `code` is [`DomError::code`]
//! and whose `message` is the `Display` text.

use crate::document::HierarchyError;

/// A DOMException raised by a DOM algorithm (WebIDL §2.8.1 "DOMException
/// names" table).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum DomError {
    /// The operation would yield an incorrect node tree (DOM §4.2.3
    /// "ensure pre-insertion validity", "replace").
    #[error("the operation would yield an incorrect node tree")]
    HierarchyRequest,
    /// The object can not be found here (e.g. a reference child that is not
    /// a child of the parent).
    #[error("the object can not be found here")]
    NotFound,
    /// The string contains invalid characters (DOM §1.5 name validation,
    /// DOM §7.1 token validation).
    #[error("the string contains invalid characters")]
    InvalidCharacter,
    /// The operation is not allowed by Namespaces in XML (DOM §1.5
    /// "validate and extract").
    #[error("the operation is not allowed by Namespaces in XML")]
    Namespace,
    /// The attribute is in use by another element.
    #[error("the attribute is in use by another element")]
    InUseAttribute,
    /// The operation is not supported.
    #[error("the operation is not supported")]
    NotSupported,
    /// The index is not in the allowed range (DOM §4.10 offsets).
    #[error("the index is not in the allowed range")]
    IndexSize,
    /// The string did not match the expected pattern (selectors, `where`
    /// arguments, empty tokens).
    #[error("the string did not match the expected pattern")]
    Syntax,
    /// The object is in an invalid state.
    #[error("the object is in an invalid state")]
    InvalidState,
    /// The object is in the wrong document.
    #[error("the object is in the wrong document")]
    WrongDocument,
    /// The supplied node is incorrect or has an incorrect ancestor for this
    /// operation (DOM ranges).
    #[error("the supplied node is incorrect or has an incorrect ancestor for this operation")]
    InvalidNodeType,
    /// The object can not be modified.
    #[error("the object can not be modified")]
    NoModificationAllowed,
    /// The operation is insecure.
    #[error("the operation is insecure")]
    Security,
    /// The operation was aborted.
    #[error("the operation was aborted")]
    Abort,
}

impl DomError {
    /// The DOMException `name` (WebIDL §2.8.1, first column).
    pub fn name(self) -> &'static str {
        match self {
            DomError::HierarchyRequest => "HierarchyRequestError",
            DomError::NotFound => "NotFoundError",
            DomError::InvalidCharacter => "InvalidCharacterError",
            DomError::Namespace => "NamespaceError",
            DomError::InUseAttribute => "InUseAttributeError",
            DomError::NotSupported => "NotSupportedError",
            DomError::IndexSize => "IndexSizeError",
            DomError::Syntax => "SyntaxError",
            DomError::InvalidState => "InvalidStateError",
            DomError::WrongDocument => "WrongDocumentError",
            DomError::InvalidNodeType => "InvalidNodeTypeError",
            DomError::NoModificationAllowed => "NoModificationAllowedError",
            DomError::Security => "SecurityError",
            DomError::Abort => "AbortError",
        }
    }

    /// The legacy `code` (WebIDL §2.8.1, the "legacy code name and value"
    /// column; 0 for names without one).
    pub fn code(self) -> u16 {
        match self {
            DomError::IndexSize => 1,
            DomError::HierarchyRequest => 3,
            DomError::WrongDocument => 4,
            DomError::InvalidCharacter => 5,
            DomError::NoModificationAllowed => 7,
            DomError::NotFound => 8,
            DomError::NotSupported => 9,
            DomError::InUseAttribute => 10,
            DomError::InvalidState => 11,
            DomError::Syntax => 12,
            DomError::Namespace => 14,
            DomError::Security => 18,
            DomError::Abort => 20,
            DomError::InvalidNodeType => 24,
        }
    }

    /// The human-readable message (same as `Display`).
    pub fn message(self) -> String {
        self.to_string()
    }
}

impl From<HierarchyError> for DomError {
    /// The primitive tree operations refuse the same trees "ensure
    /// pre-insertion validity" does: a reference node that is not a child
    /// is a NotFoundError, everything else a HierarchyRequestError.
    fn from(e: HierarchyError) -> Self {
        match e {
            HierarchyError::NotAChild => DomError::NotFound,
            HierarchyError::Cycle | HierarchyError::DocumentNode => DomError::HierarchyRequest,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_codes() {
        assert_eq!(DomError::HierarchyRequest.name(), "HierarchyRequestError");
        assert_eq!(DomError::HierarchyRequest.code(), 3);
        assert_eq!(DomError::Syntax.code(), 12);
        assert_eq!(DomError::InvalidNodeType.code(), 24);
        assert_eq!(DomError::Namespace.code(), 14);
        assert_eq!(DomError::IndexSize.name(), "IndexSizeError");
        assert!(!DomError::NotFound.message().is_empty());
        assert_eq!(
            DomError::from(HierarchyError::NotAChild),
            DomError::NotFound
        );
    }
}
