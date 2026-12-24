//! What the host and the app both say of an installed tool.

crate::wire_enum! {
    /// Who installed a tool.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Source {
        /// It was there before EVY looked.
        Found => "found",
        InstalledByEvy => "installed_by_evy",
    }
}
