use std::collections::HashSet;

use async_lsp::lsp_types::Url;

/// A type-safe container that always holds unique URLs.
pub struct UniqueUris {
    uris: Vec<Url>,
}

impl UniqueUris {
    pub fn new<T>(source: T) -> Self
    where
        T: IntoUniqueUris,
    {
        source.into_unique_uris()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Url> {
        self.uris.iter()
    }

    pub fn into_inner(self) -> Vec<Url> {
        self.uris
    }
}

impl std::ops::Deref for UniqueUris {
    type Target = [Url];

    fn deref(&self) -> &Self::Target {
        &self.uris
    }
}

impl IntoIterator for UniqueUris {
    type Item = Url;
    type IntoIter = std::vec::IntoIter<Url>;

    fn into_iter(self) -> Self::IntoIter {
        self.uris.into_iter()
    }
}

impl<'a> IntoIterator for &'a UniqueUris {
    type Item = &'a Url;
    type IntoIter = std::slice::Iter<'a, Url>;

    fn into_iter(self) -> Self::IntoIter {
        self.uris.iter()
    }
}

pub trait IntoUniqueUris {
    fn into_unique_uris(self) -> UniqueUris;
}

impl IntoUniqueUris for HashSet<Url> {
    fn into_unique_uris(self) -> UniqueUris {
        let uris = self.into_iter().collect();
        UniqueUris { uris }
    }
}

impl<V> IntoUniqueUris for std::collections::hash_map::IntoKeys<Url, V> {
    fn into_unique_uris(self) -> UniqueUris {
        let uris = self.collect();
        UniqueUris { uris }
    }
}

impl<V> IntoUniqueUris for std::collections::hash_map::Keys<'_, Url, V> {
    fn into_unique_uris(self) -> UniqueUris {
        let uris = self.cloned().collect();
        UniqueUris { uris }
    }
}

impl IntoUniqueUris for Vec<Url> {
    fn into_unique_uris(self) -> UniqueUris {
        let mut uris = self;
        uris.sort_unstable();
        uris.dedup();
        UniqueUris { uris }
    }
}

impl IntoUniqueUris for Url {
    fn into_unique_uris(self) -> UniqueUris {
        UniqueUris { uris: vec![self] }
    }
}
