//! Record immutable material inputs alongside accepted transport faces.

#[cfg(any(target_os = "macos", target_os = "windows"))]
use std::collections::BTreeMap;
use std::{ops::Range, sync::Arc};

use crate::engine::lighting::transport::TransportTriangle;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::engine::lighting::transport::rtx_bake;
use crate::engine::materials::{RawImage, ResolvedMaterial};

#[derive(Default)]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows")),
    derive(Clone, Copy)
)]
pub(in crate::engine) enum SceneAlbedo {
    #[default]
    Cpu,
    Visibility,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    Hardware(AlbedoJobs),
}

pub(in crate::engine) enum AlbedoResolution {
    Complete,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    RetryOnCpu,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    RequiredFailure,
}

impl SceneAlbedo {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub(in crate::engine) fn for_transport(has_charts: bool) -> Self {
        if has_charts && rtx_bake::full_transport_requested() {
            Self::Hardware(AlbedoJobs::default())
        } else {
            Self::Cpu
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    pub(in crate::engine) const fn for_transport(_has_charts: bool) -> Self {
        Self::Cpu
    }

    pub(in crate::engine) fn architecture_color(
        &self,
        material: Option<&ResolvedMaterial>,
    ) -> [f32; 3] {
        material.map_or([0.8; 3], |entry| {
            if matches!(self, Self::Cpu) {
                super::material_albedo(entry.tint, entry.image.as_deref())
            } else {
                [0.0; 3]
            }
        })
    }

    pub(in crate::engine) fn prop_color(
        &self,
        colors: [[f32; 4]; 3],
        uv: [[f32; 2]; 3],
        image: Option<&RawImage>,
    ) -> [f32; 3] {
        if matches!(self, Self::Cpu) {
            super::triangle_albedo([1.0; 3], colors, uv, image)
        } else {
            [0.0; 3]
        }
    }

    pub(in crate::engine) fn architecture_faces(
        &mut self,
        slot: u32,
        material: Option<&ResolvedMaterial>,
        faces: Range<usize>,
    ) {
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let _ = (slot, material, faces);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if let Self::Hardware(jobs) = self
            && let Some(entry) = material
            && !faces.is_empty()
        {
            jobs.architecture(slot, entry, faces);
        }
    }

    pub(in crate::engine) fn prop_face(
        &mut self,
        face: usize,
        colors: [[f32; 4]; 3],
        uv: [[f32; 2]; 3],
        image: Option<&Arc<RawImage>>,
    ) {
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let _ = (face, colors, uv, image);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if let Self::Hardware(jobs) = self
            && jobs.reserve(1)
        {
            let source = AlbedoSource::Prop {
                colors: colors.map(|[r, g, b, _]| [r, g, b]),
                uv,
            };
            let id = jobs.group_id(image);
            if let Some(group) = jobs.groups.get_mut(id) {
                group.jobs.push(AlbedoJob {
                    source,
                    destination: AlbedoDestination::Face(face),
                });
            } else {
                jobs.invalid = true;
            }
        }
    }

    pub(in crate::engine) fn resolve(
        self,
        triangles: &mut [TransportTriangle],
    ) -> AlbedoResolution {
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let _ = triangles;
        match self {
            Self::Cpu | Self::Visibility => AlbedoResolution::Complete,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Hardware(jobs) => rtx_bake::prepare_material_albedo(&jobs, triangles),
        }
    }
}

#[derive(Default)]
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::engine) struct AlbedoJobs {
    pub(in crate::engine::lighting) groups: Vec<AlbedoGroup>,
    group_by_image: BTreeMap<Option<usize>, usize>,
    row_by_material: BTreeMap<u32, (usize, usize)>,
    destinations: usize,
    invalid: bool,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::engine::lighting) struct AlbedoGroup {
    pub(in crate::engine::lighting) image: Option<Arc<RawImage>>,
    pub(in crate::engine::lighting) jobs: Vec<AlbedoJob>,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::engine::lighting) struct AlbedoJob {
    pub(in crate::engine::lighting) source: AlbedoSource,
    destination: AlbedoDestination,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::engine::lighting) enum AlbedoSource {
    Architecture([f32; 3]),
    Prop {
        colors: [[f32; 3]; 3],
        uv: [[f32; 2]; 3],
    },
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
enum AlbedoDestination {
    Spans(Vec<Range<usize>>),
    Face(usize),
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl AlbedoJobs {
    const fn reserve(&mut self, faces: usize) -> bool {
        let total = self.destinations.saturating_add(faces);
        // Job construction stays bounded by the largest explicit trial profile;
        // the final admission check still applies the attempt's effective limit.
        if self.invalid || total > rtx_bake::FULL_TRIANGLE_TRIAL_LIMIT {
            self.invalid = true;
            return false;
        }
        self.destinations = total;
        true
    }

    fn group_id(&mut self, image: Option<&Arc<RawImage>>) -> usize {
        let key = image.map(|value| Arc::as_ptr(value).addr());
        let groups = &mut self.groups;
        *self.group_by_image.entry(key).or_insert_with(|| {
            let next = groups.len();
            groups.push(AlbedoGroup {
                image: image.cloned(),
                jobs: Vec::new(),
            });
            next
        })
    }

    fn architecture(&mut self, slot: u32, material: &ResolvedMaterial, faces: Range<usize>) {
        if !self.reserve(faces.len()) {
            return;
        }
        if let Some(&(group, row)) = self.row_by_material.get(&slot) {
            if let Some(AlbedoJob {
                source: _,
                destination: AlbedoDestination::Spans(spans),
            }) = self
                .groups
                .get_mut(group)
                .and_then(|entry| entry.jobs.get_mut(row))
            {
                spans.push(faces);
            } else {
                self.invalid = true;
            }
            return;
        }
        let group = self.group_id(material.image.as_ref());
        let Some(entry) = self.groups.get_mut(group) else {
            self.invalid = true;
            return;
        };
        let row = entry.jobs.len();
        entry.jobs.push(AlbedoJob {
            source: AlbedoSource::Architecture(material.tint),
            destination: AlbedoDestination::Spans(vec![faces]),
        });
        let _prior = self.row_by_material.insert(slot, (group, row));
    }

    pub(in crate::engine::lighting) fn validate(
        &self,
        triangle_count: usize,
        limit: usize,
    ) -> Result<usize, String> {
        let effective = if limit == 0 {
            rtx_bake::FULL_TRIANGLE_LIMIT
        } else {
            limit
        };
        if self.invalid || triangle_count > effective {
            return Err(format!(
                "material albedo exceeds the Full geometry budget ({triangle_count} > {effective})"
            ));
        }
        let mut used = vec![false; triangle_count];
        let mut total = 0_usize;
        for group in &self.groups {
            for job in &group.jobs {
                for span in job.ranges() {
                    for index in span {
                        let filled = used
                            .get_mut(index)
                            .ok_or("missing material albedo destination")?;
                        if *filled {
                            return Err("duplicate material albedo destination".into());
                        }
                        *filled = true;
                        total = total.saturating_add(1);
                    }
                }
            }
        }
        if total != self.destinations {
            return Err("incomplete material albedo destinations".into());
        }
        Ok(total)
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl AlbedoJob {
    fn ranges(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        let (spans, face) = match &self.destination {
            AlbedoDestination::Spans(spans) => (spans.as_slice(), None),
            AlbedoDestination::Face(face) => (&[][..], Some(*face..face.saturating_add(1))),
        };
        spans.iter().cloned().chain(face)
    }

    pub(in crate::engine::lighting) fn install(
        &self,
        triangles: &mut [TransportTriangle],
        albedo: [f32; 3],
    ) -> Result<(), String> {
        for span in self.ranges() {
            let output = triangles
                .get_mut(span)
                .ok_or("missing computed albedo destination")?;
            for triangle in output {
                triangle.albedo = albedo;
            }
        }
        Ok(())
    }
}
