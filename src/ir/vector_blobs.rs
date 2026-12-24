//! Which of the outlines a vector stores by number can be found.

use super::VectorData;

/// The numbers of a node lead nowhere, and it says no outline in words either.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "it names stored outline {number}, but the envelope that holds it is missing and the node has no path"
)]
pub struct MissingOutline {
    pub number: u32,
}

impl VectorData {
    /// Whether the paths say which area the stroke covers, but not the line that it follows.
    pub(crate) fn lacks_its_line(&self) -> bool {
        self.path_commands.is_empty()
            && self.stroke_path_commands.is_empty()
            && !self.baked_stroke_paths.is_empty()
    }

    /// Every stored outline that the node names.
    pub fn blob_numbers(&self) -> impl Iterator<Item = u32> + '_ {
        let fills = self.fill_geometry_blobs.iter();
        let stored = fills.chain(&self.stroke_geometry_blobs).copied();
        self.network_blob_index.into_iter().chain(stored)
    }

    fn has_outline(&self) -> bool {
        [
            &self.path_commands,
            &self.stroke_path_commands,
            &self.baked_stroke_paths,
        ]
        .iter()
        .any(|outlines| !outlines.is_empty())
    }

    /// Forgets numbers that `find` does not know, so that the outlines in words count, and takes the new number of all others.
    ///
    /// A geometry without words beside another outline is one that draws nothing, as Figma stores for a plain line.
    pub fn settle_blobs(
        &mut self,
        find: impl Fn(u32) -> Option<u32>,
    ) -> Result<(), MissingOutline> {
        let lost = self.blob_numbers().find(|&number| find(number).is_none());
        if let Some(number) = lost.filter(|_| !self.has_outline()) {
            return Err(MissingOutline { number });
        }
        self.network_blob_index = self.network_blob_index.and_then(&find);
        for blobs in [
            &mut self.fill_geometry_blobs,
            &mut self.stroke_geometry_blobs,
        ] {
            let found: Option<Vec<u32>> = blobs.iter().map(|&number| find(number)).collect();
            *blobs = found.unwrap_or_default();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line() -> VectorData {
        VectorData {
            baked_stroke_paths: vec!["M 0 0 L 8 0 L 8 1 Z".to_owned()],
            network_blob_index: Some(7),
            fill_geometry_blobs: vec![8],
            stroke_geometry_blobs: vec![9],
            ..VectorData::default()
        }
    }

    #[test]
    fn known_numbers_are_kept_or_renumbered() {
        let mut vector = line();
        vector.settle_blobs(|number| Some(number + 100)).unwrap();
        assert!(vector.blob_numbers().eq([107, 108, 109]));
    }

    #[test]
    fn a_geometry_with_one_unknown_number_goes_back_to_its_words() {
        let mut vector = line();
        vector.stroke_geometry_blobs.push(4);
        vector
            .settle_blobs(|number| (number != 4).then_some(number))
            .unwrap();
        assert!(vector.blob_numbers().eq([7, 8]));
        assert_eq!(vector.baked_stroke_paths.len(), 1);
    }

    #[test]
    fn numbers_without_any_outline_are_refused() {
        let mut vector = VectorData {
            fill_geometry_blobs: vec![3],
            ..VectorData::default()
        };
        let untouched = vector.clone();
        assert_eq!(
            vector.settle_blobs(|_| None),
            Err(MissingOutline { number: 3 })
        );
        assert_eq!(vector, untouched);
    }
}
