//! `ChunkStatus` + `ChunkPyramid.GENERATION_PYRAMID`
//! (`ChunkStatus`, `ChunkPyramid`) — the status order
//! and the per-step dependency radii the live generator's cache satisfies.
//!
//! Vanilla compiles each step's `ChunkDependencies` as a per-Chebyshev-
//! distance array with a MAX merge across `addRequirement` calls
//! (`ChunkStep`). The array is always a non-increasing staircase
//! (`ChunkStatus.max` per slot), so it is represented here as the equivalent
//! `(required status, radius)` list: every chunk within Chebyshev `radius`
//! of the step's chunk must be at least `status`.

/// `ChunkStatus` (`ChunkStatus`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
#[repr(u8)]
pub enum ChunkStatus {
    Empty,
    StructureStarts,
    StructureReferences,
    Biomes,
    Noise,
    Surface,
    Carvers,
    Features,
    InitializeLight,
    Light,
    Spawn,
    Full,
}

impl ChunkStatus {
    /// Every status in pyramid order (`ChunkStatus.getStatusList`).
    pub const ALL: [ChunkStatus; 12] = [
        ChunkStatus::Empty,
        ChunkStatus::StructureStarts,
        ChunkStatus::StructureReferences,
        ChunkStatus::Biomes,
        ChunkStatus::Noise,
        ChunkStatus::Surface,
        ChunkStatus::Carvers,
        ChunkStatus::Features,
        ChunkStatus::InitializeLight,
        ChunkStatus::Light,
        ChunkStatus::Spawn,
        ChunkStatus::Full,
    ];

    #[inline]
    pub const fn index(self) -> u8 {
        self as u8
    }

    /// The parent status (`ChunkStatus.getParent`): the previous entry.
    pub fn parent(self) -> Option<ChunkStatus> {
        match self {
            ChunkStatus::Empty => None,
            _ => Some(ChunkStatus::ALL[self.index() as usize - 1]),
        }
    }

    /// The next status (`getStatusList().get(index + 1)`).
    pub fn next(self) -> Option<ChunkStatus> {
        ChunkStatus::ALL.get(self.index() as usize + 1).copied()
    }

    /// `isOrAfter` (`ChunkStatus`).
    #[inline]
    pub fn at_least(self, other: ChunkStatus) -> bool {
        self.index() >= other.index()
    }

    /// `ChunkStatus.getName` — the registry name without the namespace.
    pub fn name(self) -> &'static str {
        match self {
            ChunkStatus::Empty => "empty",
            ChunkStatus::StructureStarts => "structure_starts",
            ChunkStatus::StructureReferences => "structure_references",
            ChunkStatus::Biomes => "biomes",
            ChunkStatus::Noise => "noise",
            ChunkStatus::Surface => "surface",
            ChunkStatus::Carvers => "carvers",
            ChunkStatus::Features => "features",
            ChunkStatus::InitializeLight => "initialize_light",
            ChunkStatus::Light => "light",
            ChunkStatus::Spawn => "spawn",
            ChunkStatus::Full => "full",
        }
    }
}

/// One `ChunkStep` of the generation pyramid.
pub struct PyramidStep {
    pub status: ChunkStatus,
    /// Direct dependencies as `(required status, Chebyshev radius)` —
    /// `ChunkStep.directDependencies` (`ChunkPyramid` merged by
    /// `ChunkStep.Builder`).
    pub requires: &'static [(ChunkStatus, u8)],
    /// `blockStateWriteRadius` (`ChunkStep.blockStateWriteRadius`) — the
    /// chunk radius step bodies may write into. `-1` is vanilla's unset
    /// default (bodies only touch the center chunk).
    pub write_radius: i32,
}

/// `ChunkPyramid.GENERATION_PYRAMID` (`ChunkPyramid`), with each
/// step's direct dependencies expanded to the staircase `(status, radius)`
/// list (see the module docs).
///
/// Note on transitive `StructureStarts@8`: `GenEntry` advances strictly
/// monotonically through the staircase and `GenShell` is immutable once
/// published (and retained across any offline eviction margin >= 12).
/// Therefore once `StructureReferences` completes for a chunk, every
/// neighbour within Chebyshev radius 8 has already completed
/// `StructureStarts`; re-scanning all 289 neighbours on `Biomes`, `Noise`,
/// `Surface`, `Carvers`, and `Features` is a redundant no-op (1,445 extra
/// `GenCache::entry` lookups per chunk) and is omitted here.
///
/// | step | direct requirements enforced by driver |
/// |---|---|
/// | `STRUCTURE_REFERENCES` | `STARTS@8` |
/// | `BIOMES` | (transitively holds `STARTS@8`) |
/// | `NOISE` | `BIOMES@1` |
/// | `SURFACE` | `NOISE@0`, `BIOMES@1` |
/// | `CARVERS` | `SURFACE@0` |
/// | `FEATURES` | `CARVERS@1` |
/// | `INITIALIZE_LIGHT` | `FEATURES@0` |
/// | `LIGHT` | `INITIALIZE_LIGHT@1` |
/// | `SPAWN` | `LIGHT@0`, `BIOMES@1` |
/// | `FULL` | `SPAWN@0` |
pub const GENERATION_PYRAMID: [PyramidStep; 12] = [
    PyramidStep {
        status: ChunkStatus::Empty,
        requires: &[],
        write_radius: -1,
    },
    PyramidStep {
        status: ChunkStatus::StructureStarts,
        requires: &[],
        write_radius: -1,
    },
    PyramidStep {
        status: ChunkStatus::StructureReferences,
        requires: &[(ChunkStatus::StructureStarts, 8)],
        write_radius: -1,
    },
    PyramidStep {
        status: ChunkStatus::Biomes,
        requires: &[],
        write_radius: -1,
    },
    PyramidStep {
        status: ChunkStatus::Noise,
        requires: &[(ChunkStatus::Biomes, 1)],
        write_radius: 0,
    },
    PyramidStep {
        status: ChunkStatus::Surface,
        requires: &[(ChunkStatus::Noise, 0), (ChunkStatus::Biomes, 1)],
        write_radius: 0,
    },
    PyramidStep {
        status: ChunkStatus::Carvers,
        requires: &[(ChunkStatus::Surface, 0)],
        write_radius: 0,
    },
    PyramidStep {
        status: ChunkStatus::Features,
        requires: &[(ChunkStatus::Carvers, 1)],
        write_radius: 1,
    },
    PyramidStep {
        status: ChunkStatus::InitializeLight,
        requires: &[(ChunkStatus::Features, 0)],
        write_radius: -1,
    },
    PyramidStep {
        status: ChunkStatus::Light,
        requires: &[(ChunkStatus::InitializeLight, 1)],
        write_radius: -1,
    },
    PyramidStep {
        status: ChunkStatus::Spawn,
        requires: &[(ChunkStatus::Light, 0), (ChunkStatus::Biomes, 1)],
        write_radius: -1,
    },
    PyramidStep {
        status: ChunkStatus::Full,
        requires: &[(ChunkStatus::Spawn, 0)],
        write_radius: -1,
    },
];

/// `ChunkPyramid.getStepTo(status)`.
#[inline]
pub fn step_to(status: ChunkStatus) -> &'static PyramidStep {
    &GENERATION_PYRAMID[status.index() as usize]
}

/// `ChunkStep.blockStateWriteRadius` for a status (`-1` = unset).
#[inline]
pub fn write_radius(status: ChunkStatus) -> i32 {
    step_to(status).write_radius
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pyramid_is_well_formed() {
        for (i, step) in GENERATION_PYRAMID.iter().enumerate() {
            assert_eq!(step.status.index() as usize, i);
            for (status, _) in step.requires {
                assert!(status.index() < step.status.index(), "deps are earlier statuses");
            }
        }
        assert_eq!(ChunkStatus::Full.parent(), Some(ChunkStatus::Spawn));
        assert_eq!(ChunkStatus::Empty.next(), Some(ChunkStatus::StructureStarts));
        assert_eq!(ChunkStatus::Full.next(), None);
    }
}
