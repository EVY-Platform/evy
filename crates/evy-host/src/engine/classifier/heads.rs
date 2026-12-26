//! The four heads, what scores them, and why they may not load.

use std::fmt;

evy_contracts::wire_enum! {
    /// The four heads, in bundle order.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub(crate) enum Head {
        Access => "access",
        Action => "action",
        Risk => "risk",
        Category => "category",
    }
}

impl Head {
    /// Position in [`Head::ALL`].
    pub(super) fn index(self) -> usize {
        self as usize
    }
}

impl fmt::Display for Head {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Contract {
    Features,
    Policy,
}

evy_contracts::wire_enum! {
    /// Which part of the classifier did not pass its checks.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Fault {
        /// The native library is missing or is not the pinned build.
        Library => "library",
        /// It is the pinned build, and this computer does not open it.
        Opening => "opening",
        /// The packaged models do not verify, or the library refuses them.
        Bundle => "bundle",
        /// The golden vectors do not score as they were exported.
        Vectors => "vectors",
    }
}

/// Why the models did not load. The app shows it after "EVY can't check steps".
#[derive(Debug)]
pub(crate) enum LoadError {
    /// The bundle has no file of this name.
    Missing(String),
    Malformed(String),
    /// Heads, their classes or their model files belong to another head.
    SwappedHeads,
    StaleContract(Contract),
    FeatureDimension {
        expected: usize,
        found: usize,
    },
    /// The feature at this position is not the contract's.
    FeatureOrder(usize),
    ClassOrder(Head),
    /// A model scores a different number of classes than its head records.
    ModelDimension {
        head: Head,
        expected: usize,
        found: usize,
    },
    /// A threshold, margin, mode or abstention list is missing or impossible.
    Policy(Head, String),
    Checksum(Head),
    /// A value outside this field's vocabulary.
    UnknownValue(String),
    /// There is no native library.
    NoLibrary,
    /// It is not the pinned build or cannot be read, or none is pinned for this computer.
    Library(String),
    /// It is the pinned build, and does not open or lacks a symbol.
    Opening(String),
    /// The native library refused a model.
    Native(Head, String),
    /// Native probabilities drifted beyond the contract's tolerance from the exported ones.
    Parity {
        head: Head,
        drift: f64,
    },
    /// Within tolerance, resolving the exported scores with the same function disagreed.
    Decision {
        head: Head,
        id: String,
    },
}

impl LoadError {
    pub(super) fn fault(&self) -> Fault {
        match self {
            LoadError::NoLibrary | LoadError::Library(_) => Fault::Library,
            LoadError::Opening(_) => Fault::Opening,
            LoadError::Parity { .. } | LoadError::Decision { .. } => Fault::Vectors,
            LoadError::Missing(_)
            | LoadError::Malformed(_)
            | LoadError::SwappedHeads
            | LoadError::StaleContract(_)
            | LoadError::FeatureDimension { .. }
            | LoadError::FeatureOrder(_)
            | LoadError::ClassOrder(_)
            | LoadError::ModelDimension { .. }
            | LoadError::Policy(..)
            | LoadError::Checksum(_)
            | LoadError::UnknownValue(_)
            | LoadError::Native(..) => Fault::Bundle,
        }
    }
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Missing(name) => write!(f, "the bundle has no {name}"),
            LoadError::Malformed(e) => write!(f, "malformed bundle manifest: {e}"),
            LoadError::SwappedHeads => f.write_str("the bundle's heads are swapped"),
            LoadError::StaleContract(Contract::Features) => {
                f.write_str("the bundle was exported against another feature contract")
            }
            LoadError::StaleContract(Contract::Policy) => {
                f.write_str("the bundle was exported against another permission policy")
            }
            LoadError::FeatureDimension { expected, found } => {
                write!(f, "{found} features where the contract has {expected}")
            }
            LoadError::FeatureOrder(position) => {
                write!(f, "feature {position} differs from the contract")
            }
            LoadError::ClassOrder(head) => {
                write!(f, "the {head} classes differ from the contract")
            }
            LoadError::ModelDimension {
                head,
                expected,
                found,
            } => write!(
                f,
                "the {head} model scores {found} classes where the bundle records {expected}"
            ),
            LoadError::Policy(head, reason) => write!(f, "the {head} policy is invalid: {reason}"),
            LoadError::Checksum(head) => write!(f, "the {head} model's digest differs"),
            LoadError::UnknownValue(field) => {
                write!(f, "{field} has a value outside its vocabulary")
            }
            LoadError::NoLibrary => f.write_str("its library is missing"),
            LoadError::Library(e) => write!(f, "native classifier library: {e}"),
            LoadError::Opening(e) => write!(f, "its library does not open: {e}"),
            LoadError::Native(head, e) => write!(f, "the {head} model did not load: {e}"),
            LoadError::Parity { head, drift } => {
                write!(
                    f,
                    "the {head} head drifts {drift:e} from the exported probabilities"
                )
            }
            LoadError::Decision { head, id } => {
                write!(
                    f,
                    "the {head} head decides {id} differently from the exported scores"
                )
            }
        }
    }
}

impl std::error::Error for LoadError {}

/// Raw scores for a batch of checked vectors. Lives on the thread that made it.
pub(super) trait Scorer {
    /// Row-major raw scores, one row of the head's class count per vector.
    fn raw(&mut self, head: Head, batch: &[Vec<String>]) -> Result<Vec<f64>, String>;
}
