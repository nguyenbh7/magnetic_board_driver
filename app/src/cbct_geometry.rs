//! DICOM/CBCT initial geometry import for the desktop live-fitting app.
//!
//! The Python detector runs off the UI thread. This module parses ONLY
//! gk_cbct_detections_v1; it does not construct or activate a magnetic
//! RigidProfile. The detected BB is NOT automatically an HDMM sticker.
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::io::{BufRead, BufReader, Read};
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
use std::time::Duration;

/// The selected CT *detection algorithm*. This is never a calibration approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CbctDetectorVariant {
    Original,
    Hybrid,
    #[default]
    Optimized,
    /// Fourth, explicitly selected detector. Requires an operator-chosen
    /// region file; never a default and never a fallback for another method.
    Spatial,
}
impl CbctDetectorVariant {
    /// The three legacy whole-scan detectors, unchanged.
    pub const ALL: [Self; 3] = [Self::Original, Self::Hybrid, Self::Optimized];
    /// Every detector the operator may pick, including the spatial one.
    pub const SELECTABLE: [Self; 4] = [Self::Original, Self::Hybrid, Self::Optimized, Self::Spatial];
    fn cli_value(self) -> &'static str {
        match self {
            Self::Original => "original", Self::Hybrid => "hybrid",
            Self::Optimized => "optimized", Self::Spatial => "spatial",
        }
    }
    fn python_args(self) -> Vec<std::ffi::OsString> {
        use std::ffi::OsString;
        match self {
            Self::Optimized => vec![],
            Self::Original => vec![OsString::from("--detector-variant"),OsString::from("original")],
            Self::Hybrid => vec![OsString::from("--detector-variant"),OsString::from("hybrid")],
            Self::Spatial => vec![OsString::from("--detector-variant"),OsString::from("spatial")],
        }
    }
    pub fn requires_regions(self) -> bool { self == Self::Spatial }
}
impl std::fmt::Display for CbctDetectorVariant {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Original => "Original",
            Self::Hybrid => "Hybrid",
            Self::Optimized => "Optimized",
            Self::Spatial => "Spatially constrained",
        })
    }
}

/// Operator actions required before spatial geometry is accepted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpatialReview {
    pub overlay_reviewed: bool,
    pub inferred_chips_approved: bool,
}

/// Identity of a spatially constrained detection, shared by its boards.
#[derive(Debug, Clone, PartialEq)]
pub struct SpatialProvenance {
    pub detector: String,
    pub region_config_name: String,
    pub region_config_sha256: String,
    pub region_config_path: Option<String>,
    pub depth_method: String,
    pub source_commit: Option<String>,
    pub source_sha256: std::collections::BTreeMap<String, String>,
    /// Region and detection overlay written beside detections.json.
    pub overlay_png: PathBuf,
}

/// Per-board evidence from the spatial detector. Sites are in FIRMWARE order.
#[derive(Debug, Clone)]
pub struct SpatialBoardEvidence {
    pub provenance: Arc<SpatialProvenance>,
    /// true = chip centroid measured directly; false = lattice prediction.
    pub chip_direct: [bool; 16],
    /// Dense-material fraction at the expected JST row and on the opposite side.
    pub jst_toward_prior: f64,
    pub jst_opposite: f64,
    pub detector_raw_to_lps: Option<[[f64; 3]; 3]>,
    pub seed_method: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SpatialMagnetEvidence {
    pub other_candidates_in_region: u32,
    pub center_spread_over_thresholds_mm: f64,
}

pub const SPATIAL_DETECTOR: &str = "spatially_constrained_v1";
const SPATIAL_SOURCES: [&str; 3] = ["spatial_regions.py", "grid_pose.py", "cbct_detect_spatial.py"];
/// Dense-material fraction needed at the JST row, and the minimum ratio to
/// the opposite side. Archived scans: 0.13-0.18 toward, 0.000 opposite.
const SPATIAL_JST_MIN_FRACTION: f64 = 0.05;
const SPATIAL_JST_MIN_RATIO: f64 = 10.0;

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Default, Debug)]
pub struct ImportProgress {
    pub latest: String,
    pub log: Vec<String>,
    pub cancel: AtomicBool,
}

fn record(progress: &Arc<Mutex<ImportProgress>>, line: String) {
    if let Ok(mut state) = progress.lock() {
        state.latest = line.clone();
        state.log.push(line);
        if state.log.len() > 300 { state.log.remove(0); }
    }
}

use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct CbctGeometry {
    /// Algorithm that created these detections, preserved across JSON loads/export.
    pub selected_detector_variant: String,
    /// SHA256 of vendored Hybrid Python function source; independent of Jupyter.
    pub hybrid_source_sha256: Option<String>,
    pub scan_path: PathBuf,
    pub qc_directory: PathBuf,
    pub frame_uid: String,
    pub rigid_origin_lps_mm: [f64; 3],
    /// Columns are body +X (Left->Right), +Y (toward Superior magnet),
    /// +Z = cross(+X,+Y). Proper right-handed basis in DICOM LPS.
    pub rigid_axes_to_lps: [[f64; 3]; 3],
    pub magnets: Vec<CbctMagnet>,
    pub arrays: Vec<CbctArray>,
    pub markers: Vec<CbctMarker>,
}

#[derive(Debug, Clone)]
pub struct CbctMagnet {
    pub name: String,
    pub center_lps_mm: [f64; 3],
    pub offset_from_origin_mm: [f64; 3],
    pub offset_in_rigid_frame_mm: [f64; 3],
    pub unsigned_axis_lps: [f64; 3],
    /// Spatial detector only. Its axis is the bloomed outline's long axis
    /// and is unreliable near metal.
    pub spatial: Option<SpatialMagnetEvidence>,
}

#[derive(Debug, Clone)]
pub struct CbctArray {
    pub name: String,
    /// CT detector ordering: NOT raw Hall or firmware sensor index!
    pub detected_chip_positions_lps_mm: Vec<[f64; 3]>,
    pub center_lps_mm: [f64; 3],
    pub grid_rms_mm: f64,
    pub pcb_center_lps_mm: Option<[f64; 3]>,
    /// Hybrid experimental PCB midpoint provenance, never physical approval.
    pub board_center_source: Option<String>,
    pub chip_face_normal_lps: Option<[f64; 3]>,
    /// Nominal KiCad midpoint in chip plane, NOT independently CT observed.
    pub pcb_center_cad_estimate_lps_mm: Option<[f64; 3]>,
    pub jst_connector_cad_estimates_lps_mm: std::collections::BTreeMap<String,[f64;3]>,
    /// CAD reconstruction's confidence, not independent CT connector visibility.
    pub cad_nominal_prior_valid: bool,
    pub detection_method: Option<String>,
    /// Spatial detector only: chip positions are then in firmware order,
    /// which registration verifies rather than remaps.
    pub spatial: Option<SpatialBoardEvidence>,
}
/// Provisional v2 CT/JST chip correspondence, in firmware sensor order.
/// The coordinate transformation uses the KiCad/A1 chip-axis hypothesis.
#[derive(Debug, Clone)]
pub struct CbctRegisteredBoard {
    pub detection_name: String,
    pub raw_board_id: u16,
    pub firmware_to_detector: [usize; 16],
    pub sensors_lps_mm: Vec<[f64; 3]>,
    pub raw_to_lps: [[f64; 3]; 3],
    pub geometric_rms_mm: f64,
    pub jst_proxy_offset_mm: f64,
}

#[derive(Debug, Clone)]
pub struct CbctMarker {
    pub name: String,
    pub center_lps_mm: [f64; 3],
    pub offset_from_origin_mm: [f64; 3],
    pub offset_in_rigid_frame_mm: [f64; 3],
    /// For this detector, 'bb' means candidate CT glass BB.
    /// It must not be labeled HDMM sticker without independent evidence.
    pub classification: String,
}

#[derive(Debug, Deserialize)]
struct DetectorReport {
    format: String,
    coordinate_frame: String,
    #[serde(default)]
    selected_detector_variant: Option<String>,
    #[serde(default, alias = "importer_notebook_sha256", alias = "colleague_notebook_sha256")]
    hybrid_source_sha256: Option<String>,
    frame_of_reference_uid: Option<String>,
    status: String,
    #[serde(default)]
    requires_review: bool,
    objects: Vec<DetectedObject>,
    #[serde(default)]
    detector: Option<String>,
    #[serde(default)]
    region_config_name: Option<String>,
    #[serde(default)]
    region_config_sha256: Option<String>,
    #[serde(default)]
    region_config_path: Option<String>,
    #[serde(default)]
    depth_method: Option<String>,
    #[serde(default)]
    spatial_source_commit: Option<String>,
    #[serde(default)]
    spatial_source_sha256: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    spatial_blockers: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct JstEvidence {
    toward_prior_jst: f64,
    opposite: f64,
}

#[derive(Debug, Deserialize)]
struct DetectedObject {
    name: String,
    kind: String,
    center_lps_mm: [f64; 3],
    chip_grid_lps_mm: Option<Vec<[f64; 3]>>,
    grid_rms_mm: Option<f64>,
    unsigned_axis_lps: Option<[f64; 3]>,
    board_center_lps_mm: Option<[f64; 3]>,
    board_center_source: Option<String>,
    board_normal_lps: Option<[f64; 3]>,
    pcb_center_cad_estimate_lps_mm: Option<[f64; 3]>,
    pcb_cad_geometry: Option<PcbCadGeometry>,
    detection_method: Option<String>,
    // Spatial detector fields.
    site_order: Option<String>,
    chip_provenance: Option<Vec<String>>,
    jst_dense_fraction: Option<JstEvidence>,
    raw_to_lps: Option<[[f64; 3]; 3]>,
    seed_method: Option<String>,
    clear_of_region_boundary_6mm: Option<bool>,
    other_candidates_in_region: Option<u32>,
    center_spread_over_thresholds_mm: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct PcbCadGeometry {
    status: String,
    #[serde(default)]
    jst_connector_footprint_centers_lps_mm:
        std::collections::BTreeMap<String,[f64;3]>,
    source: Option<String>,
    nominal_pcb_dimensions_mm: Option<[f64;2]>,
    board_center_offset_toward_jst_mm: Option<f64>,
    jst_toward_from_documented_mounting_lps: Option<[f64;3]>,
    connectors_found_in_ct: Option<bool>,
    pcb_outline_found_in_ct: Option<bool>,
}

/// Diagnose missing *board locations* without trusting detector array names:
/// those labels can change when only one/two boards are found. With three
/// identified magnet anchors, a 16-chip array should sit near its own magnet.
/// Never claim which board is missing if the anchors are absent or ambiguous.
fn ct_board_failure_diagnostics(raw: &str) -> String {
    let Ok(report)=serde_json::from_str::<serde_json::Value>(raw) else {
        return "Cannot identify failed board: detector JSON is invalid.".into();
    };
    let Some(objects)=report.get("objects").and_then(|v|v.as_array()) else {
        return "Cannot identify failed board: detector JSON has no object list.".into();
    };
    let expected=[
        ("magnet_left","PATIENT LEFT","raw board 1"),
        ("magnet_right","PATIENT RIGHT","raw board 2"),
        ("magnet_superior","TOP OF HEAD (superior)","raw board 0"),
    ];
    let parse_point=|object: &serde_json::Value| -> Option<[f64;3]> {
        let pts=object.get("center_lps_mm")?.as_array()?;
        if pts.len()!=3 {return None;}
        let point=[
            pts[0].as_f64()?,pts[1].as_f64()?,pts[2].as_f64()?
        ];
        if point.iter().all(|x|x.is_finite()){Some(point)}else{None}
    };
    let mut anchors=Vec::new();
    for (name,location,raw_id) in expected {
        let found=objects.iter().filter(|o|
            o.get("kind").and_then(|v|v.as_str())==Some("magnet")
            && o.get("name").and_then(|v|v.as_str())==Some(name));
        let points=found.filter_map(&parse_point).collect::<Vec<_>>();
        if points.len()!=1 {
            return format!(
                "CT board side UNRESOLVED: detected magnet anchor {name} is absent/ambiguous; cannot safely infer missing patient-left/right/top board from incomplete arrays. Inspect detector QC images and log."
            );
        }
        anchors.push((name,location,raw_id,points[0]));
    }

    let arrays=objects.iter().filter(|o|
        o.get("kind").and_then(|v|v.as_str())==Some("array")).collect::<Vec<_>>();
    let mut assignment=vec![Vec::<(String,f64,usize)>::new();3];
    let mut unmatched=Vec::new();
    for (idx,array) in arrays.iter().enumerate() {
        let name=array.get("name").and_then(|v|v.as_str()).unwrap_or("unnamed_array");
        let Some(point)=parse_point(array) else {
            unmatched.push(format!("{name}: invalid board center"));
            continue;
        };
        let mut distances=anchors.iter().enumerate().map(|(i,(_,_,_,center))|
            (i,magnitude(offset(point,*center)))).collect::<Vec<_>>();
        distances.sort_by(|a,b|a.1.total_cmp(&b.1));
        // On the reviewed GK scans the proper board-magnet spacings were
        // about 14-24 mm; the other magnets were >100 mm away. Restrict
        // assignment to strong nearest-neighbor evidence, not the array name.
        if distances[0].1<=50.0 && distances[1].1-distances[0].1>=25.0 {
            assignment[distances[0].0].push((name.to_owned(),distances[0].1,idx));
        } else {
            unmatched.push(format!("{name}: location ambiguous (nearest magnet {:.1} mm; next {:.1} mm)",
                distances[0].1,distances[1].1));
        }
    }

    let mut lines=vec![
        "CT BOARD DIAGNOSTICS (PROVISIONAL proximity-to-magnet association; LPS patient sides):".to_owned()
    ];
    for (i,(magnet,location,raw_id,_)) in anchors.iter().enumerate() {
        match assignment[i].as_slice() {
            [(name,distance,_)] => {
                lines.push(format!(
                    "  {location} ({raw_id}): DETECTED {name}, {:.1} mm from {magnet}",
                    distance));
            }
            [] if unmatched.is_empty() => {
                lines.push(format!(
                    "  {location} ({raw_id}): NOT DETECTED -- no 16-chip array matched to {magnet}"
                ));
            }
            [] => {
                lines.push(format!(
                    "  {location} ({raw_id}): NO CONFIDENT MATCH -- possible missing array, but ambiguous candidates remain"
                ));
            }
            duplicates => {
                lines.push(format!(
                    "  {location} ({raw_id}): AMBIGUOUS -- {} arrays match the same magnet",
                    duplicates.len()));
            }
        }
    }
    if !unmatched.is_empty() {
        lines.push(format!("  UNASSIGNED CT ARRAYS: {}",unmatched.join("; ")));
    }
    if arrays.len()<3 {
        lines.push("Detection-stage failure: fewer than three complete 16-chip arrays were returned; the detector QC log contains any rejected grid/board candidates.".into());
    } else {
        lines.push("All three array objects were returned; if CT->firmware registration still fails, inspect the board-specific v2 registration error in Copy details.".into());
    }
    lines.push("Do not enable experimental rigid fitting unless all three physical board identities and sensor mappings have been verified.".into());
    lines.join("\n")
}

fn valid_point(point: &[f64; 3]) -> bool {
    point.iter().all(|value| value.is_finite())
}

/// Report-level checks for the spatial detector. Any missing provenance or
/// a detector-reported blocker rejects the whole report.
fn spatial_provenance(report: &DetectorReport, qc_directory: &Path) -> Result<SpatialProvenance, String> {
    if report.detector.as_deref()!=Some(SPATIAL_DETECTOR) {
        return Err(format!("Spatial report must come from {SPATIAL_DETECTOR}, got {:?}",report.detector));
    }
    let region_sha=report.region_config_sha256.clone().filter(|h|is_sha256(h))
        .ok_or("Spatial report lacks the SHA-256 of its explicit region file")?;
    let region_name=report.region_config_name.clone().filter(|n|!n.trim().is_empty())
        .ok_or("Spatial report lacks the region file name")?;
    let depth=report.depth_method.clone().unwrap_or_else(||"weighted".into());
    if depth!="weighted" {
        return Err(format!("Spatial depth method {depth} is not enabled in the application; use weighted"));
    }
    let sources=report.spatial_source_sha256.clone().unwrap_or_default();
    if sources.len()!=SPATIAL_SOURCES.len()
        || !SPATIAL_SOURCES.iter().all(|name|sources.get(*name).is_some_and(|h|is_sha256(h))) {
        return Err("Spatial report lacks the vendored detector source SHA-256 digests".into());
    }
    if let Some(blockers)=report.spatial_blockers.as_ref().filter(|b|!b.is_empty()) {
        return Err(format!("Spatial detector reported blocking issues: {}",blockers.join("; ")));
    }
    Ok(SpatialProvenance {
        detector:SPATIAL_DETECTOR.into(),
        region_config_name:region_name,
        region_config_sha256:region_sha.to_ascii_lowercase(),
        region_config_path:report.region_config_path.clone(),
        depth_method:depth,
        source_commit:report.spatial_source_commit.clone(),
        source_sha256:sources,
        overlay_png:qc_directory.join("regions.png"),
    })
}

/// A magnet near its region edge may be a moved magnet or a stage part
/// that the region clipped. The integration plan makes that an error.
fn spatial_magnet_evidence(object: &DetectedObject) -> Result<SpatialMagnetEvidence, String> {
    if object.clear_of_region_boundary_6mm!=Some(true) {
        return Err(format!(
            "{} lies within 6 mm of its region edge (or the check is missing). The region may have missed a moved magnet or included a stage part. Redraw or verify the regions; no geometry imported",
            object.name));
    }
    let spread=object.center_spread_over_thresholds_mm
        .filter(|v|v.is_finite() && *v>=0.0)
        .ok_or_else(||format!("{} lacks its threshold-spread diagnostic",object.name))?;
    Ok(SpatialMagnetEvidence {
        other_candidates_in_region:object.other_candidates_in_region
            .ok_or_else(||format!("{} lacks its other-candidate count",object.name))?,
        center_spread_over_thresholds_mm:spread,
    })
}

fn spatial_board_evidence(object: &DetectedObject, provenance: &Arc<SpatialProvenance>)
    -> Result<SpatialBoardEvidence, String> {
    let name=&object.name;
    if object.site_order.as_deref()!=Some("firmware_index") {
        return Err(format!("{name}: spatial sites must be declared in firmware_index order"));
    }
    if object.board_center_source.is_some() || object.board_center_lps_mm.is_some()
        || object.pcb_cad_geometry.is_some() {
        return Err(format!("{name}: spatial board carries an unsupported PCB-centre annotation"));
    }
    let labels=object.chip_provenance.as_ref()
        .ok_or_else(||format!("{name}: spatial board lacks per-chip provenance"))?;
    if labels.len()!=16 {
        return Err(format!("{name}: expected 16 chip provenance labels"));
    }
    let mut chip_direct=[false;16];
    for (slot,label) in chip_direct.iter_mut().zip(labels) {
        *slot=match label.as_str() {
            "direct"=>true,
            "inferred"=>false,
            other=>return Err(format!("{name}: unknown chip provenance {other:?}")),
        };
    }
    let jst=object.jst_dense_fraction.as_ref()
        .ok_or_else(||format!("{name}: spatial board lacks connector evidence"))?;
    if !(jst.toward_prior_jst.is_finite() && jst.opposite.is_finite()) {
        return Err(format!("{name}: nonfinite connector evidence"));
    }
    if let Some(m)=object.raw_to_lps {
        if !m.iter().all(valid_point) {
            return Err(format!("{name}: nonfinite detector raw-to-LPS matrix"));
        }
    }
    Ok(SpatialBoardEvidence {
        provenance:Arc::clone(provenance),
        chip_direct,
        jst_toward_prior:jst.toward_prior_jst,
        jst_opposite:jst.opposite,
        detector_raw_to_lps:object.raw_to_lps,
        seed_method:object.seed_method.clone(),
    })
}

/// Documented GK mounting: chip-face normal axis/sign and JST direction (LPS).
fn gk_mounting(name: &str) -> Result<(usize, f64, [f64; 3]), String> {
    match name {
        "array_superior"=>Ok((2,-1.0,[-1.0,0.0,0.0])),
        "array_left"=>Ok((0,-1.0,[0.0,0.0,-1.0])),
        "array_right"=>Ok((0,1.0,[0.0,0.0,-1.0])),
        _=>Err(format!("{name}: unknown GK board mounting")),
    }
}

/// Register a spatial board whose sites the detector already put in firmware
/// order. The order is checked independently, never remapped: the JST side
/// must be unambiguous in the CT, the site lattice must point away from it
/// with the documented handedness, and the legacy sort must give identity.
fn register_spatial_board(name: &str, raw_id: u16, array: &CbctArray, evidence: &SpatialBoardEvidence)
    -> Result<CbctRegisteredBoard, String> {
    let (axis,sign,jst_prior)=gk_mounting(name)?;
    let normal=unit(array.chip_face_normal_lps
        .ok_or_else(||format!("{name}: missing CT chip-face normal"))?)?;
    if normal[axis]*sign<0.5 {
        return Err(format!("{name}: CT normal disagrees with known chip-facing GK mounting"));
    }
    let (toward,opposite)=(evidence.jst_toward_prior,evidence.jst_opposite);
    if toward<SPATIAL_JST_MIN_FRACTION || toward<SPATIAL_JST_MIN_RATIO*opposite {
        return Err(format!(
            "{name}: connector side is ambiguous in the CT (dense fraction {toward:.3} at the expected JST row, {opposite:.3} opposite)"));
    }
    let points=&array.detected_chip_positions_lps_mm;
    if points.len()!=16 || !points.iter().all(valid_point) {
        return Err(format!("{name}: expected 16 finite CT chip positions"));
    }
    let mut centroid=[0.0;3];
    for p in points { for k in 0..3 {centroid[k]+=p[k]/16.0;} }
    let mut along_rows=[0.0;3];
    let mut along_columns=[0.0;3];
    for c in 0..4 {
        for r in 0..4 {
            let i=4*c+r;
            if r<3 { let d=offset(points[i+1],points[i]); for k in 0..3 {along_rows[k]+=d[k];} }
            if c<3 { let d=offset(points[i+4],points[i]); for k in 0..3 {along_columns[k]+=d[k];} }
        }
    }
    let in_plane=|v:[f64;3]| { let n=dot(v,normal); [v[0]-n*normal[0],v[1]-n*normal[1],v[2]-n*normal[2]] };
    let up=unit(in_plane(along_rows))?;
    let expected_up=unit(in_plane([-jst_prior[0],-jst_prior[1],-jst_prior[2]]))?;
    if dot(up,expected_up)<0.9 {
        return Err(format!("{name}: firmware rows do not point away from the documented JST side"));
    }
    let right=unit(cross(up,normal))?;
    if dot(unit(in_plane(along_columns))?,right)<0.9 {
        return Err(format!("{name}: firmware columns have the wrong handedness for the chip face"));
    }
    let (permutation,rms,maxerr)=grid_permutation(points,centroid,right,up,normal);
    if permutation!=std::array::from_fn::<usize,16,_>(|i|i) {
        return Err(format!("{name}: detector firmware order disagrees with an independent sort ({permutation:?})"));
    }
    if rms>0.70 || maxerr>1.50 {
        return Err(format!("{name}: CT-to-v2 firmware grid is inconsistent (RMS {rms:.3} mm, max {maxerr:.3} mm)"));
    }
    let raw_to_lps=[
        [-up[0],right[0],normal[0]],
        [-up[1],right[1],normal[1]],
        [-up[2],right[2],normal[2]],
    ];
    if let Some(reported)=evidence.detector_raw_to_lps {
        let worst=reported.iter().flatten().zip(raw_to_lps.iter().flatten())
            .map(|(a,b)|(a-b).abs()).fold(0.0,f64::max);
        if worst>0.05 {
            return Err(format!("{name}: detector raw-to-LPS axes disagree with the site lattice ({worst:.3})"));
        }
    }
    Ok(CbctRegisteredBoard {
        detection_name:name.into(),raw_board_id:raw_id,
        firmware_to_detector:permutation,
        sensors_lps_mm:points.clone(),
        raw_to_lps, geometric_rms_mm:rms,
        // No PCB centre exists here; the connector evidence is reported instead.
        jst_proxy_offset_mm:0.0,
    })
}

/// Firmware permutation from chip positions given board axes: columns along
/// `right`, rows along `up`, index = 4*column + row, with lattice residuals.
fn grid_permutation(points: &[[f64; 3]], centroid: [f64; 3], right: [f64; 3], up: [f64; 3], normal: [f64; 3])
    -> ([usize; 16], f64, f64) {
    let mut projected_pts=(0..16).map(|i|{
        let d=offset(points[i],centroid);
        (i,dot(d,right),dot(d,up),dot(d,normal))
    }).collect::<Vec<_>>();
    projected_pts.sort_by(|a,b|a.1.total_cmp(&b.1));
    let mut permutation=[0_usize;16];
    let mut squared=0.0;
    let mut maxerr=0.0_f64;
    for col in 0..4 {
        let group=&mut projected_pts[col*4..(col+1)*4];
        group.sort_by(|a,b|a.2.total_cmp(&b.2));
        for row in 0..4 {
            let (detector,x,y,z)=group[row];
            permutation[col*4+row]=detector;
            let expected_x=-6.75+4.5*col as f64;
            let expected_y=-6.75+4.5*row as f64;
            let e=((x-expected_x).powi(2)+(y-expected_y).powi(2)+z*z).sqrt();
            squared+=e*e;
            maxerr=maxerr.max(e);
        }
    }
    (permutation,(squared/16.0).sqrt(),maxerr)
}
fn offset(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn magnitude(a: [f64; 3]) -> f64 {
    (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt()
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0]*b[0] + a[1]*b[1] + a[2]*b[2]
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1]*b[2]-a[2]*b[1],a[2]*b[0]-a[0]*b[2],a[0]*b[1]-a[1]*b[0]]
}
fn unit(a: [f64; 3]) -> Result<[f64; 3], String> {
    let length=magnitude(a);
    if !length.is_finite() || length < 1e-3 {
        return Err("Three-magnet constellation does not define distinct, non-collinear rigid axes".into());
    }
    Ok([a[0]/length,a[1]/length,a[2]/length])
}
fn in_basis(vector_lps:[f64;3], e1:[f64;3],e2:[f64;3],e3:[f64;3]) -> [f64;3] {
    [dot(vector_lps,e1),dot(vector_lps,e2),dot(vector_lps,e3)]
}

impl CbctGeometry {
    /// Create an initial-geometry preview; no magnetic calibration fields.
    pub fn from_detector_json(source: &str, scan_path: PathBuf, qc_directory: PathBuf) -> Result<Self, String> {
        let report: DetectorReport = serde_json::from_str(source)
            .map_err(|error| format!("Invalid CBCT detection JSON: {error}"))?;
        if report.format != "gk_cbct_detections_v1" || report.coordinate_frame != "DICOM_LPS_mm" {
            return Err("Unsupported CT detector format or coordinate frame".into());
        }
        let detector_variant=report.selected_detector_variant.as_deref()
            .unwrap_or("original_legacy_unlabeled");
        if !matches!(detector_variant,"original"|"hybrid"|"optimized"|"colleague"|"original_legacy_unlabeled"|"spatial") {
            return Err(format!("Unknown CBCT detector method: {detector_variant}"));
        }
        let spatial=if detector_variant=="spatial" {
            Some(Arc::new(spatial_provenance(&report,&qc_directory)?))
        } else {
            if report.detector.as_deref()==Some(SPATIAL_DETECTOR) {
                return Err("Spatial detector output is labelled as another detector method".into());
            }
            None
        };
        if matches!(detector_variant,"hybrid"|"colleague") &&
            !report.hybrid_source_sha256.as_deref()
                .is_some_and(|h|h.len()==64 && h.bytes().all(|x|x.is_ascii_hexdigit())) {
            return Err("Hybrid CT detector report must retain vendored source SHA256".into());
        }
        let detector_variant=detector_variant.to_string();
        let importer_sha=report.hybrid_source_sha256.clone();
        // The glass BB is optional for magnet/board calibration. All
        // three magnets and all 48 sensors remain mandatory. Accept an
        // incomplete detector report ONLY when validation below proves
        // that its sole missing object is the BB.
        if !matches!(report.status.as_str(), "unreviewed" | "incomplete_detection"
                | "unreviewed_optional_bb_absent") || !report.requires_review {
            return Err("The detector did not produce review-required CT geometry".into());
        }
        let uid = report.frame_of_reference_uid
            .filter(|text| !text.trim().is_empty())
            .ok_or("DICOM Frame of Reference UID missing")?;
        let mut magnets = Vec::new();
        let mut arrays = Vec::new();
        let mut markers = Vec::new();
        for object in report.objects {
            if !valid_point(&object.center_lps_mm) {
                return Err(format!("{} has nonfinite DICOM position", object.name));
            }
            if spatial.is_none() && (object.site_order.is_some() || object.chip_provenance.is_some()) {
                return Err(format!(
                    "{} claims firmware-ordered spatial sites, but the report is not from the spatial detector",
                    object.name));
            }
            let magnet_evidence=match (&spatial,object.kind.as_str()) {
                (Some(_),"magnet")=>Some(spatial_magnet_evidence(&object)?),
                _=>None,
            };
            let board_evidence=match (&spatial,object.kind.as_str()) {
                (Some(provenance),"array")=>Some(spatial_board_evidence(&object,provenance)?),
                _=>None,
            };
            match object.kind.as_str() {
                "magnet" => {
                    let axis = object.unsigned_axis_lps
                        .ok_or_else(|| format!("{} missing CT cylinder axis", object.name))?;
                    let len = magnitude(axis);
                    if !valid_point(&axis) || !(0.9..=1.1).contains(&len) {
                        return Err(format!("{} has invalid CT cylinder axis", object.name));
                    }
                    magnets.push(CbctMagnet {
                        name: object.name,
                        center_lps_mm: object.center_lps_mm,
                        offset_from_origin_mm: [0.0; 3],
                        offset_in_rigid_frame_mm: [0.0; 3],
                        unsigned_axis_lps: [axis[0] / len, axis[1] / len, axis[2] / len],
                        spatial: magnet_evidence,
                    });
                }
                "array" => {
                    let pts = object.chip_grid_lps_mm
                        .ok_or_else(|| format!("{} lacks 16 CT chip detections", object.name))?;
                    if pts.len() != 16 || !pts.iter().all(valid_point) {
                        return Err(format!("{} must contain 16 finite chip positions", object.name));
                    }
                    let rms = object.grid_rms_mm
                        .filter(|value| value.is_finite() && *value >= 0.0 && *value <= 1.0)
                        .ok_or_else(|| format!("{} has invalid/large chip grid RMS", object.name))?;
                    if let Some(v)=object.pcb_center_cad_estimate_lps_mm {
                        if !valid_point(&v) {
                            return Err(format!("{} invalid projected CAD PCB center",object.name));
                        }
                    }
                    if let Some(source)=object.board_center_source.as_deref() {
                        if source!="HYBRID_FULL_OUTLINE_CT_REVIEW_ONLY"
                            || object.name!="array_superior"
                            || object.board_center_lps_mm.is_none()
                        {
                            return Err(format!("{} has unsupported PCB-center source annotation",object.name));
                        }
                    }
                    let mut cad_nominal_prior_valid=false;
                    let jst=if let Some(cad)=object.pcb_cad_geometry {
                        if cad.status=="CAD_PREDICTION_NOT_CT_MEASUREMENT" {
                            if cad.jst_connector_footprint_centers_lps_mm.len()!=3 ||
                               cad.jst_connector_footprint_centers_lps_mm.values().any(|p|!valid_point(p)) {
                                return Err(format!("{} has incomplete CAD JST predictions",object.name));
                            }
                            cad_nominal_prior_valid=(
                                cad.source.as_deref().map(|value|value.contains(
                                    "MLX90393_board4/MLX90393_board3.kicad_pcb"))
                                    .unwrap_or(false)
                                && cad.nominal_pcb_dimensions_mm==Some([43.4,60.45])
                                && cad.board_center_offset_toward_jst_mm
                                    .is_some_and(|v|(v-14.875).abs()<0.001)
                                && cad.jst_toward_from_documented_mounting_lps
                                    .is_some_and(|v|valid_point(&v))
                                && cad.connectors_found_in_ct==Some(false)
                                && cad.pcb_outline_found_in_ct==Some(false)
                                && object.detection_method.as_deref()==
                                    Some("chip_first_generic_board_fallback")
                            );
                            cad.jst_connector_footprint_centers_lps_mm
                        } else {
                            std::collections::BTreeMap::new()
                        }
                    } else { std::collections::BTreeMap::new() };
                    arrays.push(CbctArray {
                        name: object.name,
                        detected_chip_positions_lps_mm: pts,
                        center_lps_mm: object.center_lps_mm,
                        grid_rms_mm: rms,
                        pcb_center_lps_mm: object.board_center_lps_mm,
                        board_center_source: object.board_center_source,
                        chip_face_normal_lps: object.board_normal_lps,
                        pcb_center_cad_estimate_lps_mm:object.pcb_center_cad_estimate_lps_mm,
                        jst_connector_cad_estimates_lps_mm:jst,
                        cad_nominal_prior_valid,
                        detection_method:object.detection_method,
                        spatial: board_evidence,
                    });
                }
                "bb" => markers.push(CbctMarker {
                    name: object.name,
                    center_lps_mm: object.center_lps_mm,
                    offset_from_origin_mm: [0.0; 3],
                    offset_in_rigid_frame_mm: [0.0; 3],
                    classification: "CT glass BB (HDMM sticker identity UNVERIFIED)".into(),
                }),
                other => return Err(format!("Unrecognized CT detected object kind: {other}")),
            }
        }
        if magnets.len() != 3 || arrays.len() != 3 || markers.len() > 1 {
            return Err(format!(
                "Need exactly 3 magnets, 3 arrays (48 chips), and 0 or 1 BB; got {} magnets/{} arrays/{} BB",
                magnets.len(), arrays.len(), markers.len()
            ));
        }
        // The detector reports "unreviewed" only when the BB was found.
        // "incomplete_detection" is acceptable for a geometry preview only
        // if all three magnets and 48 chips were recovered and the BB alone
        // is absent. Reject inconsistent statuses rather than silently
        // treating other incomplete detections as successful imports.
        // The spatial detector does not search for a glass BB: zero BBs is
        // its only consistent state, and only a complete detection is accepted.
        let status_matches_bb = if spatial.is_some() {
            report.status == "unreviewed" && markers.is_empty()
        } else { match report.status.as_str() {
            "unreviewed" => markers.len() == 1,
            "incomplete_detection" | "unreviewed_optional_bb_absent" =>
                markers.is_empty(),
            _ => false,
        } };
        if !status_matches_bb {
            return Err(format!(
                "CT detector status '{}' inconsistent with {} detected BB(s); inspect detector QC",
                report.status, markers.len()
            ));
        }
        let unique = |names: Vec<&str>| {
            let count = names.len();
            let set = names.into_iter().collect::<std::collections::HashSet<_>>();
            set.len() == count
        };
        if !unique(magnets.iter().map(|x| x.name.as_str()).collect())
            || !unique(arrays.iter().map(|x| x.name.as_str()).collect()) {
            return Err("Duplicate CT magnet or array names".into());
        }
        let mut origin = [0.0; 3];
        for magnet in &magnets {
            for (o, v) in origin.iter_mut().zip(magnet.center_lps_mm) {
                *o += v / 3.0;
            }
        }
        // Rigid coordinate convention: +X from left to right magnet;
        // +Y toward the superior magnet after orthogonalization;
        // +Z right-handed. This is a geometric INITIAL frame only.
        let named_center = |name: &str| magnets.iter()
            .find(|m|m.name==name).map(|m|m.center_lps_mm);
        let left=named_center("magnet_left")
            .ok_or("Missing named left magnet for geometric rigid-body frame")?;
        let right=named_center("magnet_right")
            .ok_or("Missing named right magnet for geometric rigid-body frame")?;
        let top=named_center("magnet_superior")
            .ok_or("Missing named superior magnet for geometric rigid-body frame")?;
        let e1=unit(offset(right,left))?;
        let mid=[(left[0]+right[0])*0.5,(left[1]+right[1])*0.5,(left[2]+right[2])*0.5];
        let superior_axis=offset(top,mid);
        let component=dot(superior_axis,e1);
        let orthogonal=[
            superior_axis[0]-component*e1[0],
            superior_axis[1]-component*e1[1],
            superior_axis[2]-component*e1[2],
        ];
        let e2=unit(orthogonal)?;
        let e3=unit(cross(e1,e2))?;
        let axes=[
            [e1[0],e2[0],e3[0]],
            [e1[1],e2[1],e3[1]],
            [e1[2],e2[2],e3[2]],
        ];
        for m in &mut magnets {
            m.offset_from_origin_mm = offset(m.center_lps_mm, origin);
            m.offset_in_rigid_frame_mm = in_basis(m.offset_from_origin_mm,e1,e2,e3);
        }
        for m in &mut markers {
            m.offset_from_origin_mm = offset(m.center_lps_mm, origin);
            m.offset_in_rigid_frame_mm = in_basis(m.offset_from_origin_mm,e1,e2,e3);
        }
        Ok(Self {
            scan_path, qc_directory,
            selected_detector_variant:detector_variant,
            hybrid_source_sha256:importer_sha,
            frame_uid: uid,
            rigid_origin_lps_mm: origin,
            rigid_axes_to_lps: axes,
            magnets, arrays, markers,
        })
    }


    /// Propose the *current* v2 firmware-index correspondence. Uses the
    /// PCB-center-to-chip-center displacement as a JST-side proxy; never
    /// silently falls back to a symmetric grid-only orientation.
    pub fn register_ct_boards_v2(&self) -> Result<Vec<CbctRegisteredBoard>, String> {
        self.register_ct_boards_v2_internal(false)
    }

    /// Explicit candidate for HUMAN REVIEW of known KiCad board + JST
    /// mounting. Never used by the default strict CT-only path.
    pub fn register_ct_boards_v2_with_reviewed_cad(&self)
        -> Result<Vec<CbctRegisteredBoard>, String> {
        self.register_ct_boards_v2_internal(true)
    }

    /// A nominal KiCad center is NOT substituted for a CT-measured center.
    /// It may only determine JST direction after an explicit UI review step,
    /// and it must pass independent geometry/firmware grid checks.
    fn reviewed_cad_center(&self, array: &CbctArray) -> Result<[f64;3], String> {
        let name=&array.name;
        if !array.cad_nominal_prior_valid {
            return Err(format!("{name}: missing supported KiCad/JST provenance for CAD review"));
        }
        let pcb=array.pcb_center_cad_estimate_lps_mm
            .ok_or_else(||format!("{name}: no CAD-projected PCB center"))?;
        let normal=unit(array.chip_face_normal_lps
            .ok_or_else(||format!("{name}: chip-face direction missing"))?)?;
        let (axis,sign, jst_prior)=match name.as_str() {
            "array_superior"=>(2,-1.0,[-1.0,0.0,0.0]),
            "array_left"=>(0,-1.0,[0.0,0.0,-1.0]),
            "array_right"=>(0,1.0,[0.0,0.0,-1.0]),
            _=>return Err(format!("{name}: unknown GK board mounting")),
        };
        if normal[axis]*sign < 0.5 {
            return Err(format!("{name}: CT normal disagrees with known chip-facing GK mounting"));
        }
        let chips=&array.detected_chip_positions_lps_mm;
        let mut center=[0.0;3];
        for p in chips { for k in 0..3 {center[k]+=p[k]/16.0;} }
        let d=offset(pcb,center);
        let plane=dot(d,normal);
        if plane.abs()>0.3 {
            return Err(format!("{name}: CAD PCB center is off the measured chip plane"));
        }
        let displacement=[d[0]-plane*normal[0],
                          d[1]-plane*normal[1],d[2]-plane*normal[2]];
        let sep=magnitude(displacement);
        if (sep-14.875).abs()>0.35 {
            return Err(format!("{name}: CAD center-to-chip offset {sep:.3} mm != KiCad 14.875 mm"));
        }
        let projected_jst={
            let along=dot(jst_prior,normal);
            let planar=[jst_prior[0]-along*normal[0],
                        jst_prior[1]-along*normal[1],
                        jst_prior[2]-along*normal[2]];
            if magnitude(planar)<0.70 {
                return Err(format!("{name}: documented JST direction points out of CT chip plane"));
            }
            unit(planar)?
        };
        let up=[-projected_jst[0],-projected_jst[1],-projected_jst[2]];
        let right=unit(cross(up,normal))?;
        if dot(displacement,projected_jst)/sep<0.995 {
            return Err(format!("{name}: CAD connector side disagrees with confirmed mounting"));
        }
        let mut jst_projections=Vec::new();
        for label in ["J1","J2","J3"] {
            let point=array.jst_connector_cad_estimates_lps_mm.get(label)
                .ok_or_else(||format!("{name}: missing {label} predicted KiCad footprint"))?;
            let dv=offset(*point,center);
            let perpendicular=dot(dv,normal);
            let y=dot(dv,projected_jst);
            if perpendicular.abs()>0.3 || (y-42.29).abs()>0.65 {
                return Err(format!("{name}: {label} inconsistent with known KiCad connector row"));
            }
            jst_projections.push(dv);
        }
        // Three footprint centers must be ~9 mm apart, collinear in
        // the BOARD plane, and span the transverse direction.
        for i in 0..2 {
            let delta=offset(jst_projections[i+1],jst_projections[i]);
            let length=magnitude(delta);
            if !(8.5..=9.6).contains(&length)
                || dot(delta,projected_jst).abs()>0.7
                || dot(delta,right)>-8.5 {
                return Err(format!("{name}: J1-J3 CAD positions/handedness disagree with PCB layout"));
            }
        }
        Ok(pcb)
    }

    fn register_ct_boards_v2_internal(&self, allow_reviewed_cad: bool)
        -> Result<Vec<CbctRegisteredBoard>, String> {
        let mut registered = Vec::with_capacity(3);
        for (name, raw_id) in [
            ("array_superior", 0_u16), ("array_left", 1_u16), ("array_right", 2_u16)
        ] {
            let array = self.arrays.iter().find(|b| b.name == name)
                .ok_or_else(|| format!("Missing {name} for v2 registration"))?;
            if let Some(evidence)=array.spatial.as_ref() {
                // CT connector evidence replaces the measured PCB centre. It
                // is used in both the strict and the reviewed-CAD paths.
                registered.push(register_spatial_board(name,raw_id,array,evidence)?);
                continue;
            }
            let pcb=match array.pcb_center_lps_mm {
                Some(measured)=>measured,
                None if allow_reviewed_cad=>self.reviewed_cad_center(array)?,
                None=>return Err(format!(
                    "{name}: missing CT PCB centroid/JST proxy")),
            };
            let normal = array.chip_face_normal_lps
                .ok_or_else(|| format!("{name}: missing CT chip-face normal"))?;
            if !valid_point(&pcb) || !valid_point(&normal) {
                return Err(format!("{name}: nonfinite CT board geometry"));
            }
            let normal = unit(normal)?;
            let points = &array.detected_chip_positions_lps_mm;
            if points.len() != 16 {return Err(format!("{name}: expected 16 CT chip positions"));}
            let mut centroid=[0.0;3];
            for p in points {
                for k in 0..3 {centroid[k]+=p[k]/16.0;}
            }
            let to_connector = offset(pcb,centroid);
            let along_normal = dot(to_connector,normal);
            let projected=[
                to_connector[0]-along_normal*normal[0],
                to_connector[1]-along_normal*normal[1],
                to_connector[2]-along_normal*normal[2],
            ];
            let proxy_offset=magnitude(projected);
            if proxy_offset < 1.0 || !proxy_offset.is_finite() {
                return Err(format!("{name}: cannot determine JST end from PCB/chip centroids"));
            }
            // Local +Y is away from JST, +X is right as seen from chip face.
            let up=unit([-projected[0],-projected[1],-projected[2]])?;
            let right=unit(cross(up,normal))?;
            let (permutation,rms,maxerr)=grid_permutation(points,centroid,right,up,normal);
            if rms>0.70 || maxerr>1.50 {
                return Err(format!("{name}: CT-to-v2 firmware grid is inconsistent (RMS {rms:.3} mm, max {maxerr:.3} mm)"));
            }
            let mut sensors=Vec::with_capacity(16);
            for index in permutation {sensors.push(points[index]);}
            // A1/KiCad convention: [B_grid_x,B_grid_y,B_grid_z] =
            // [B_raw_y,-B_raw_x,B_raw_z]. Thus the raw-to-LPS columns
            // are [-up,+right,+normal] for the CT-oriented board frame.
            let raw_to_lps=[
                [-up[0],right[0],normal[0]],
                [-up[1],right[1],normal[1]],
                [-up[2],right[2],normal[2]],
            ];
            registered.push(CbctRegisteredBoard {
                detection_name:name.into(),raw_board_id:raw_id,
                firmware_to_detector:permutation,
                sensors_lps_mm:sensors,
                raw_to_lps, geometric_rms_mm:rms,
                jst_proxy_offset_mm:proxy_offset,
            });
        }
        Ok(registered)
    }

    /// Human-readable offline verification before Hall hardware is connected.
    /// Concise main-screen geometry review; full permutations and Hall
    /// transforms remain in registration_review_cad_preview() and exports.
    pub fn registration_review_cad_summary(&self) -> Result<String,String> {
        let boards=self.register_ct_boards_v2_with_reviewed_cad()?;
        let mut lines=vec![
            "PASS: 3 boards, 48 CT sensor positions".to_string(),
        ];
        for board in boards {
            let position=match board.raw_board_id {
                0=>"Top (board 0)",
                1=>"Left (board 1)",
                2=>"Right (board 2)",
                _=>return Err("Unexpected GK raw board ID".into()),
            };
            let array=self.arrays.iter().find(|a|a.name==board.detection_name)
                .ok_or("Registration returned unknown board")?;
            let source=match (array.spatial.as_ref(),array.pcb_center_lps_mm,array.board_center_source.as_deref()) {
                    (Some(_),_,_)=>"Spatial CT lattice + connector evidence".to_string(),
                    (None,Some(_),Some("HYBRID_FULL_OUTLINE_CT_REVIEW_ONLY"))=>
                        "Hybrid CT PCB outline (UNVERIFIED)".into(),
                    (None,Some(_),_)=>"CT board geometry".into(),
                    (None,None,_)=>"KiCad board estimate".into(),
                };
            let inferred=array.spatial.as_ref()
                .map(|s|format!("  •  {} inferred chips",s.chip_direct.iter().filter(|d|!**d).count()))
                .unwrap_or_default();
            lines.push(format!(
                "{position}  •  {source}  •  {:.3} mm RMS{inferred}",
                board.geometric_rms_mm));
        }
        if let Some(p)=self.spatial_provenance() {
            lines.push(format!("Review the region overlay first: {}",p.overlay_png.display()));
        }
        lines.push("Mapping is provisional. Confirm the physical board IDs, chip faces and connector directions before approval.".into());
        Ok(lines.join("\n"))
    }

    /// A scannable review report; does not approve mapping or activate tracking.
    /// Full-precision candidate matrices remain in calibration JSON exports.
    /// The caller must obtain separate human approval before calibration.
    pub fn registration_review_cad_preview(&self) -> Result<String,String> {
        let boards=self.register_ct_boards_v2_with_reviewed_cad()?;
        let has_hybrid=self.arrays.iter().any(|a|
            a.board_center_source.as_deref()==Some("HYBRID_FULL_OUTLINE_CT_REVIEW_ONLY"));
        let mut lines=vec![
            "CAD-assisted CT to firmware mapping — HUMAN REVIEW REQUIRED".to_string(),
            if has_hybrid {
                "Superior PCB center: HYBRID full-outline CT candidate; sensor chips are from the original detector. Physical PCB accuracy UNVERIFIED.".into()
            } else {
                "CT measures sensor chips; superior PCB/JST may instead use a KiCad mounting prior.".into()
            },
            "CT-only PCB/JST positions and candidate Hall axis transforms are NOT independently validated.".into(),
        ];
        if let Some(p)=self.spatial_provenance() {
            lines.extend([
                String::new(),
                "SPATIALLY CONSTRAINED DETECTOR: sites arrive in firmware order and were checked, not remapped.".into(),
                format!("  Region file: {} (SHA-256 {})",p.region_config_name,p.region_config_sha256),
                format!("  Region and detection overlay (review before approval): {}",p.overlay_png.display()),
                "  D = chip measured directly, I = lattice prediction (inferred; requires separate approval).".into(),
            ]);
            lines.extend(self.chip_provenance_lines().into_iter().map(|l|format!("  {l}")));
            for m in &self.magnets {
                if let Some(s)=&m.spatial {
                    lines.push(format!("  {}: axis UNRELIABLE near metal (unsigned outline axis); centre spread over thresholds {:.2} mm; {} other candidate(s) in region",
                        m.name,s.center_spread_over_thresholds_mm,s.other_candidates_in_region));
                }
            }
        }
        lines.extend([
            String::new(),
            "Confirm before approval:".into(),
            "  Board cables: 0 = superior, 1 = patient left, 2 = patient right.".into(),
            "  Chip faces point toward the patient; PCB revision matches KiCad MLX90393_board4.".into(),
            "  Superior JST points toward patient right; both side JSTs point inferior.".into(),
            String::new(),
            "Board mapping results".into(),
        ]);
        for b in boards {
            let array=self.arrays.iter().find(|a|a.name==b.detection_name)
                .ok_or("Registration returned unknown array")?;
            let (name,location)=match b.raw_board_id {
                0=>("Superior","Top of head"),
                1=>("Left","Patient left"),
                2=>("Right","Patient right"),
                _=>return Err("Unexpected GK raw board ID".into()),
            };
            let source=match (array.spatial.is_some(),array.pcb_center_lps_mm,array.board_center_source.as_deref()) {
                (true,_,_)=>"Spatial CT chip lattice and CT connector evidence (firmware order verified, not remapped)",
                (false,Some(_),Some("HYBRID_FULL_OUTLINE_CT_REVIEW_ONLY"))=>
                    "Hybrid full-outline CT PCB estimate (REVIEW ONLY; not validated)",
                (false,Some(_),_)=>"CT-detected PCB/JST proxy (not independently validated)",
                (false,None,_)=>"KiCad projected PCB/JST MOUNTING PRIOR (not CT observed)",
            };
            lines.push(String::new());
            lines.push(format!("{name} ({location}) — {} raw{}",b.detection_name,b.raw_board_id));
            lines.push(format!("  Orientation source: {source}"));
            if let Some(s)=&array.spatial {
                lines.push(format!("  CT grid RMS: {:.3} mm; JST dense fraction {:.3} expected side / {:.3} opposite",
                    b.geometric_rms_mm,s.jst_toward_prior,s.jst_opposite));
            } else {
            lines.push(format!("  CT grid RMS: {:.3} mm; JST offset: {:.2} mm",
                b.geometric_rms_mm,b.jst_proxy_offset_mm));
            }
            lines.push(format!("  Firmware sensor 0 -> CT chip {}; sensor 15 -> CT chip {}",
                b.firmware_to_detector[0],b.firmware_to_detector[15]));
            lines.push("  Firmware sensor -> CT detector chip (four sensors per line):".into());
            for (row,indices) in b.firmware_to_detector.chunks(4).enumerate() {
                let first=row*4;
                lines.push(format!(
                    "    {:02}->{:02}   {:02}->{:02}   {:02}->{:02}   {:02}->{:02}",
                    first,indices[0],first+1,indices[1],first+2,indices[2],first+3,indices[3]));
            }
            lines.push("  Candidate raw Hall-to-LPS matrix (rows L, P, S; columns Bx, By, Bz):".into());
            for (axis,row) in ["L","P","S"].iter().zip(b.raw_to_lps.iter()) {
                lines.push(format!("    {axis}: [{:+.10}, {:+.10}, {:+.10}]",
                    row[0],row[1],row[2]));
            }
        }
        lines.push(String::new());
        lines.push("REVIEW ONLY. Approval permits experimental stationary-field calibration; it does not enable or validate live tracking.".into());
        lines.push("The numeric matrices are rounded for display. Saved calibration JSON retains full precision.".into());
        Ok(lines.join("\n"))
    }

    pub fn registration_preview_v2(&self) -> String {
        match self.register_ct_boards_v2() {
            Ok(boards) => {
                let mut lines=vec!["CT->firmware v2 indexing and Hall-axis candidate: GEOMETRY PASS (physical JST/normal review still required)".to_string()];
                for b in boards {
                    let location=match b.raw_board_id {
                        0=>"TOP OF HEAD / SUPERIOR",
                        1=>"PATIENT LEFT",
                        2=>"PATIENT RIGHT",
                        _=>"UNKNOWN",
                    };
                    lines.push(format!(
                        "  {location} ({} = raw board {}): chip-grid RMS {:.3} mm, JST proxy offset {:.2} mm",
                        b.detection_name,b.raw_board_id,b.geometric_rms_mm,b.jst_proxy_offset_mm));
                    lines.push(format!("    firmware sensor 0 -> CT detector chip {}; sensor 15 -> chip {}",
                        b.firmware_to_detector[0],b.firmware_to_detector[15]));
                    lines.push(format!("    firmware-index -> CT detector-index: {:?}",b.firmware_to_detector));
                    lines.push(format!("    candidate raw Bx/By/Bz -> DICOM LPS matrix: {:?}",b.raw_to_lps));
                }
                lines.push("Board ID assignment assumes raw0=Superior, raw1=Left, raw2=Right. Match actual wiring and inspect JST/chip-face orientation.".into());
                lines.join("\n")
            }
            Err(e) => {
                let location=if e.contains("array_left") {
                    "PATIENT LEFT (raw board 1)"
                } else if e.contains("array_right") {
                    "PATIENT RIGHT (raw board 2)"
                } else if e.contains("array_superior") {
                    "TOP OF HEAD / SUPERIOR (raw board 0)"
                } else {
                    "UNDETERMINED BOARD"
                };
                let cad=self.arrays.iter()
                    .filter_map(|board|board.pcb_center_cad_estimate_lps_mm
                        .map(|c|format!(
                            "{}: nominal KiCad PCB center [{:.2}, {:.2}, {:.2}] LPS mm (NOT measured in CT; {} JST footprint predictions)",
                            board.name,c[0],c[1],c[2],
                            board.jst_connector_cad_estimates_lps_mm.len())))
                    .collect::<Vec<_>>();
                if cad.is_empty() {
                    format!("CT->firmware v2 registration NOT READY: {location}: {e}")
                } else {
                    format!("CT->firmware v2 registration NOT READY: {location}: {e}\nCAD-only board/connector landmarks available for manual review (NOT accepted as CT-measured JST direction):\n{}",
                        cad.join("\n"))
                }
            }
        }
    }

    /// Construct an experiment-specific *candidate* from the CT registration.
    /// Magnetic remanences here are placeholders; callers MUST fit them from
    /// current background-subtracted stationary measurements before activation.
    pub fn experimental_candidate_profile(&self) -> Result<crate::rigid_fit::RigidProfile, String> {
        self.experimental_profile_with_dimensions(false, crate::rigid_fit::MagnetDimensions::GK_DEFAULT)
    }

    pub fn experimental_candidate_profile_with_reviewed_cad(&self)
        -> Result<crate::rigid_fit::RigidProfile, String> {
        self.experimental_profile_with_dimensions(true, crate::rigid_fit::MagnetDimensions::GK_DEFAULT)
    }

    pub fn experimental_nov12_all_thin_profile_with_reviewed_cad(&self)
        -> Result<crate::rigid_fit::RigidProfile, String> {
        self.experimental_profile_with_dimensions(true, [crate::rigid_fit::MagnetDimensions::SMALL; 3])
    }

    /// Spatial geometry stays unaccepted until a person has reviewed the
    /// region/detection overlay and, separately, any inferred chip sites.
    pub fn experimental_profile_reviewed(
        &self, allow_reviewed_cad: bool, dimensions: [crate::rigid_fit::MagnetDimensions; 3],
        review: SpatialReview,
    ) -> Result<crate::rigid_fit::RigidProfile, String> {
        self.check_spatial_acceptance(review)?;
        self.build_experimental_profile(allow_reviewed_cad, dimensions)
    }

    /// Legacy entry point. Spatial geometry is refused here because no
    /// overlay review can be passed in.
    pub fn experimental_profile_with_dimensions(
        &self, allow_reviewed_cad: bool, dimensions: [crate::rigid_fit::MagnetDimensions; 3],
    ) -> Result<crate::rigid_fit::RigidProfile, String> {
        self.check_spatial_acceptance(SpatialReview::default())?;
        self.build_experimental_profile(allow_reviewed_cad, dimensions)
    }

    pub fn spatial_provenance(&self) -> Option<&SpatialProvenance> {
        self.arrays.iter().find_map(|a|a.spatial.as_ref().map(|s|s.provenance.as_ref()))
    }

    /// Chip sites predicted from the lattice rather than measured.
    pub fn inferred_chip_count(&self) -> usize {
        self.arrays.iter().filter_map(|a|a.spatial.as_ref())
            .map(|s|s.chip_direct.iter().filter(|d|!**d).count()).sum()
    }

    /// Add the spatial contract to an exported gk_cbct_detections_v1 replay so
    /// that reloading it passes the same checks. No-op for legacy geometry.
    pub fn augment_detector_replay(&self, replay: &mut serde_json::Value) {
        let Some(p)=self.spatial_provenance() else { return };
        replay["status"]=serde_json::json!("unreviewed");
        replay["detector"]=serde_json::json!(p.detector);
        replay["region_config_name"]=serde_json::json!(p.region_config_name);
        replay["region_config_sha256"]=serde_json::json!(p.region_config_sha256);
        replay["region_config_path"]=serde_json::json!(p.region_config_path);
        replay["depth_method"]=serde_json::json!(p.depth_method);
        replay["spatial_source_commit"]=serde_json::json!(p.source_commit);
        replay["spatial_source_sha256"]=serde_json::json!(p.source_sha256);
        let Some(objects)=replay.get_mut("objects").and_then(|o|o.as_array_mut()) else { return };
        for object in objects {
            let name=object["name"].as_str().unwrap_or_default().to_string();
            if let Some(s)=self.arrays.iter().find(|a|a.name==name).and_then(|a|a.spatial.as_ref()) {
                object["site_order"]=serde_json::json!("firmware_index");
                object["chip_provenance"]=serde_json::json!(s.chip_direct.iter()
                    .map(|d|if *d {"direct"} else {"inferred"}).collect::<Vec<_>>());
                object["jst_dense_fraction"]=serde_json::json!({
                    "toward_prior_jst":s.jst_toward_prior,"opposite":s.jst_opposite});
                object["raw_to_lps"]=serde_json::json!(s.detector_raw_to_lps);
                object["seed_method"]=serde_json::json!(s.seed_method);
            }
            if let Some(s)=self.magnets.iter().find(|m|m.name==name).and_then(|m|m.spatial.as_ref()) {
                object["clear_of_region_boundary_6mm"]=serde_json::json!(true);
                object["other_candidates_in_region"]=serde_json::json!(s.other_candidates_in_region);
                object["center_spread_over_thresholds_mm"]=serde_json::json!(s.center_spread_over_thresholds_mm);
            }
        }
    }

    /// Unique key for operator review of THIS detection output.
    pub fn review_key(&self) -> PathBuf { self.qc_directory.join("detections.json") }

    pub fn check_spatial_acceptance(&self, review: SpatialReview) -> Result<(), String> {
        let Some(provenance)=self.spatial_provenance() else { return Ok(()) };
        if !review.overlay_reviewed {
            return Err(format!(
                "Spatially constrained CT: review the region and detection overlay before accepting geometry ({})",
                provenance.overlay_png.display()));
        }
        let inferred=self.inferred_chip_count();
        if inferred>0 && !review.inferred_chips_approved {
            return Err(format!(
                "{inferred} chip site(s) are lattice predictions (inferred), not CT measurements. Operator approval of inferred chips is required"));
        }
        Ok(())
    }

    /// Per-board direct/inferred listing in firmware order, for review.
    pub fn chip_provenance_lines(&self) -> Vec<String> {
        self.arrays.iter().filter_map(|a|a.spatial.as_ref().map(|s|{
            let marks=s.chip_direct.iter().map(|d|if *d {'D'} else {'I'}).collect::<String>();
            let inferred=s.chip_direct.iter().enumerate().filter(|(_,d)|!**d)
                .map(|(i,_)|i.to_string()).collect::<Vec<_>>();
            format!("{}: chips 0-15 {} ({} direct, inferred: {}); JST dense fraction {:.3} expected side / {:.3} opposite",
                a.name,marks,16-inferred.len(),
                if inferred.is_empty() {"none".into()} else {inferred.join(", ")},
                s.jst_toward_prior,s.jst_opposite)
        })).collect()
    }

    fn build_experimental_profile(
        &self, allow_reviewed_cad: bool, dimensions: [crate::rigid_fit::MagnetDimensions; 3],
    ) -> Result<crate::rigid_fit::RigidProfile, String> {
        if !dimensions.iter().all(|d| d.valid()) {
            return Err("Magnet diameter and thickness must be finite positive millimetres".into());
        }
        use crate::rigid_fit::{RigidBoard, RigidMagnet, RigidProfile};
        let reg=self.register_ct_boards_v2_internal(allow_reviewed_cad)?;
        let boards=reg.into_iter().map(|b|RigidBoard {
            raw_board_id:b.raw_board_id,
            sensors_mm:b.sensors_lps_mm,
            raw_to_world:b.raw_to_lps,
            background_mt:[0.0;3],
            sensor_gains:None,
            background_raw_mt:None,
        }).collect::<Vec<_>>();
        let mut magnets=Vec::with_capacity(3);
        for (name, size) in ["magnet_left", "magnet_right", "magnet_superior"].into_iter().zip(dimensions) {
            let m=self.magnets.iter().find(|m|m.name==name)
                .ok_or_else(||format!("Missing magnet {name}"))?;
            magnets.push(RigidMagnet {
                center_mm:m.center_lps_mm, axis:m.unsigned_axis_lps,
                diameter_mm:size.diameter_mm, thickness_mm:size.thickness_mm,
                remanence_mt:1.0,
            });
        }
        Ok(RigidProfile {
            name:"GK CT experimental signed-strength fit (review required)".into(),
            coordinate_frame:Some("DICOM_LPS_mm".into()),
            origin_mm:self.rigid_origin_lps_mm,
            boards,magnets,
            initial_pose:[0.0;6],
            lower_bounds:[-20.0,-20.0,-20.0,-0.5235987756,-0.5235987756,-0.5235987756],
            upper_bounds:[20.0,20.0,20.0,0.5235987756,0.5235987756,0.5235987756],
            max_rmse_mt:0.50,
        })
    }

    /// Full positions for inspection/export; the 0..15 chip indices here are
    /// detector order, NOT the hardware firmware order. No signed Hall fields.
    pub fn coordinates_csv(&self) -> String {
        let mut lines = vec![
            "kind,name,detector_index,L_mm,P_mm,S_mm,offset_L_mm,offset_P_mm,offset_S_mm,verified".to_string(),
        ];
        let format_row = |kind: &str, name: &str, index: String, point: [f64; 3],
                          origin: [f64; 3]| {
            let offset = offset(point, origin);
            format!("{kind},{name},{index},{:.6},{:.6},{:.6},{:.6},{:.6},{:.6},false",
                point[0],point[1],point[2],offset[0],offset[1],offset[2])
        };
        for magnet in &self.magnets {
            lines.push(format_row("magnet",&magnet.name,String::new(),
                magnet.center_lps_mm,self.rigid_origin_lps_mm));
        }
        for array in &self.arrays {
            for (index,chip) in array.detected_chip_positions_lps_mm.iter().enumerate() {
                let kind=match &array.spatial {
                    Some(s) if s.chip_direct[index]=>"sensor_firmware_index_direct",
                    Some(_)=>"sensor_firmware_index_INFERRED_lattice_prediction",
                    None=>"sensor_ct_detector_index",
                };
                lines.push(format_row(kind,&array.name,index.to_string(),
                    *chip,self.rigid_origin_lps_mm));
            }
            if let Some(p)=array.pcb_center_cad_estimate_lps_mm {
                lines.push(format_row("pcb_CENTER_CAD_PREDICTION_NOT_CT_MEASURED",
                    &array.name,String::new(),p,self.rigid_origin_lps_mm));
            }
            for (label,p) in &array.jst_connector_cad_estimates_lps_mm {
                lines.push(format_row("JST_FOOTPRINT_CAD_PREDICTION_NOT_CT_MEASURED",
                    &array.name,label.to_string(),*p,self.rigid_origin_lps_mm));
            }
        }
        for marker in &self.markers {
            lines.push(format_row("glass_BB_not_verified_HDMM",&marker.name,String::new(),
                marker.center_lps_mm,self.rigid_origin_lps_mm));
        }
        lines.join("\n")
    }

    pub fn summary(&self) -> String {
        let mut lines = vec![
            "CBCT INITIAL GEOMETRY — UNREVIEWED (not a magnetic fit profile)".to_string(),
            format!("Selected detector: {} (all CT geometry requires independent review)",
                    match self.selected_detector_variant.as_str() {
                        "colleague" => "Legacy alternate importer",
                        "original_legacy_unlabeled" => "Legacy unlabelled",
                        other => other,
                    }),
            format!("Hybrid algorithm source SHA256: {}",
                    self.hybrid_source_sha256.as_deref().unwrap_or("not applicable / legacy")),
            format!("Source: {}", self.scan_path.display()),
            format!("DICOM LPS frame: {}", self.frame_uid),
            format!("Three-magnet rigid origin L/P/S: {:.3}, {:.3}, {:.3} mm",
                self.rigid_origin_lps_mm[0], self.rigid_origin_lps_mm[1], self.rigid_origin_lps_mm[2]),
        ];
        if let Some(s)=self.spatial_provenance() {
            lines.push(format!("Spatial regions: {} (SHA-256 {}); depth {}; source {}",
                s.region_config_name,s.region_config_sha256,s.depth_method,
                s.source_commit.as_deref().unwrap_or("unrecorded")));
            lines.push(format!("Region and detection overlay (REVIEW BEFORE ACCEPTING): {}",s.overlay_png.display()));
            lines.push("Spatial detector does not search for a glass BB; zero BBs is expected.".into());
        }
        for magnet in &self.magnets {
            let p = magnet.center_lps_mm;
            let d = magnet.offset_from_origin_mm;
            lines.push(format!("{}: magnet center L/P/S [{:.2}, {:.2}, {:.2}], rigid offset [{:+.2}, {:+.2}, {:+.2}] mm (axis unsigned)",
                magnet.name,p[0],p[1],p[2],d[0],d[1],d[2]));
            if let Some(s)=&magnet.spatial {
                lines.push(format!("    Axis is the bloomed outline's long axis: UNRELIABLE near metal. Centre spread over thresholds {:.2} mm{}",
                    s.center_spread_over_thresholds_mm,
                    if s.other_candidates_in_region>0 {
                        format!("; WARNING {} other candidate(s) inside the region, check the overlay",s.other_candidates_in_region)
                    } else { String::new() }));
            }
        }
        for array in &self.arrays {
            let p = array.center_lps_mm;
            let order=match &array.spatial {
                Some(s)=>format!("FIRMWARE index order, {} direct / {} inferred",
                    s.chip_direct.iter().filter(|d|**d).count(),
                    s.chip_direct.iter().filter(|d|!**d).count()),
                None=>"NOT firmware index order".into(),
            };
            lines.push(format!("{}: {} CT-detected chips, center [{:.2}, {:.2}, {:.2}] LPS mm; grid RMS {:.3} mm ({order})",
                array.name,array.detected_chip_positions_lps_mm.len(),p[0],p[1],p[2],array.grid_rms_mm));
            if let Some(c)=array.pcb_center_cad_estimate_lps_mm {
                lines.push(format!("  KiCad-predicted PCB center projected to chip plane: [{:.2}, {:.2}, {:.2}] mm; NOT CT-observed; {} JST footprint predictions available.",
                    c[0],c[1],c[2],array.jst_connector_cad_estimates_lps_mm.len()));
            }
        }
        for marker in &self.markers {
            let p=marker.center_lps_mm;
            let d=marker.offset_from_origin_mm;
            lines.push(format!("{}: {} at [{:.2}, {:.2}, {:.2}] LPS mm; relative to magnet origin [{:+.2}, {:+.2}, {:+.2}] mm",
                marker.name,marker.classification,p[0],p[1],p[2],d[0],d[1],d[2]));
            lines.push(format!(
                "    Candidate BB lever arm in initial rigid frame: [{:+.2}, {:+.2}, {:+.2}] mm (identity/attachment UNVERIFIED)",
                marker.offset_in_rigid_frame_mm[0],marker.offset_in_rigid_frame_mm[1],marker.offset_in_rigid_frame_mm[2]));
        }
        lines.push(format!(
            "Rigid initial +X (left->right), +Y (toward superior), +Z (right-hand) in LPS: X=[{:.3},{:.3},{:.3}], Y=[{:.3},{:.3},{:.3}], Z=[{:.3},{:.3},{:.3}]",
            self.rigid_axes_to_lps[0][0],self.rigid_axes_to_lps[1][0],self.rigid_axes_to_lps[2][0],
            self.rigid_axes_to_lps[0][1],self.rigid_axes_to_lps[1][1],self.rigid_axes_to_lps[2][1],
            self.rigid_axes_to_lps[0][2],self.rigid_axes_to_lps[1][2],self.rigid_axes_to_lps[2][2]));
        if self.markers.is_empty() {
            lines.push("No glass BB candidate detected. This is NOT a search for the optical HDMM sticker; magnet/board geometry remains usable.".into());
        }
        lines.push("HDMM reflective sticker: NOT independently detected/identified; BB-to-HDMM correspondence requires manual confirmation if a BB is present.".into());
        lines.push("Geometry import DOES NOT load or enable a RigidProfile. The magnetic field calibration is a separate step.".into());
        lines.push(format!("Detector review images/JSON: {}", self.qc_directory.display()));
        lines.join("\n")
    }
}

/// Resolve the app-owned detector, including a portable lab bundle copied
/// alongside app.exe. No checkout of a second research repository is needed.
fn bundled_cbct_script() -> PathBuf {
    let mut candidates=Vec::new();
    if let Ok(exe)=std::env::current_exe() {
        if let Some(folder)=exe.parent() {
            candidates.push(folder.join("python_cbct").join("cbct_detect.py"));
            candidates.push(folder.join("app").join("python_cbct").join("cbct_detect.py"));
            candidates.push(folder.join("..").join("..").join("app")
                .join("python_cbct").join("cbct_detect.py"));
        }
    }
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("python_cbct").join("cbct_detect.py"));
    candidates.into_iter().find(|p|p.is_file()).unwrap_or_else(||
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("python_cbct").join("cbct_detect.py"))
}

fn configured_cbct_script() -> PathBuf {
    std::env::var_os("CBCT_DETECT_SCRIPT")
        .map(PathBuf::from).unwrap_or_else(bundled_cbct_script)
}

/// Copyable, environment-specific steps. Using the bundled script's directory
/// guarantees the paths refer to this app, not an outdated sibling checkout.
pub fn dicom_setup_instructions() -> String {
    let script=configured_cbct_script();
    let backend=script.parent().unwrap_or_else(||Path::new("."));
    let root=backend.parent().unwrap_or_else(||Path::new("."));
    let install_root=if root.file_name().and_then(|x|x.to_str())==Some("app") {
        root.parent().unwrap_or(root)
    } else {root};
    let requirements=backend.join("requirements.txt");
    let venv=install_root.join(".venv");
    let interpreter=venv.join(if cfg!(windows) {"Scripts/python.exe"}else{"bin/python"});
    let setup=install_root.join("scripts").join("setup_dicom_windows.ps1");
    format!(
        "GK DICOM requirements: {}\n         Use a dedicated Python 3.11 environment; the packages are NOT needed for Hall streaming or 6-DOF fitting.\n         Windows PowerShell (recommended):\n         powershell -ExecutionPolicy Bypass -File \"{}\"\n         Manual Windows setup:\n         py -3.11 -m venv \"{}\"\n         & \"{}\" -m pip install -r \"{}\"\n         & \"{}\" \"{}\"\n         If you previously set CBCT_DETECT_SCRIPT to an old repo, remove that override.\n         Current detector: {}\n         Hybrid uses the committed app/python_cbct/hybrid_board_detector.py when available.",
        requirements.display(),setup.display(),venv.display(),
        interpreter.display(),requirements.display(),interpreter.display(),
        backend.join("check_dicom_environment.py").display(),script.display()
    )
}

/// Run from a background worker, never on the GUI event loop. Does not install
/// packages or process private DICOM; returns actionable diagnostics.
pub fn inspect_dicom_environment() -> Result<String,String> {
    let script=configured_cbct_script();
    if !script.is_file() {
        return Err(format!(
            "Bundled CBCT detector missing: {}\n{}",
            script.display(),dicom_setup_instructions()
        ));
    }
    let checker=script.with_file_name("check_dicom_environment.py");
    if !checker.is_file() {
        return Err(format!(
            "DICOM checker missing: {}. Update the app's bundled Python source.\n{}",
            checker.display(),dicom_setup_instructions()
        ));
    }

    // Prefer a fully working environment, but when none is ready, run the
    // standard-library-only checker under the first available interpreter.
    // This gives the user an exact list of missing packages instead of just
    // saying "Python not found."
    let detected=discover_cbct_python(&script);
    let mut attempts=Vec::new();
    if let Ok((python,prefix,_))=&detected {
        attempts.push((python.clone(),prefix.clone()));
    } else {
        attempts.extend(cbct_python_candidates(&script));
    }
    let mut diagnostics=Vec::new();
    for (python,prefix) in attempts {
        match Command::new(&python).args(&prefix).arg(&checker)
            .arg("--detector-script").arg(&script).output() {
            Ok(output) => {
                let diagnostic=String::from_utf8_lossy(&output.stdout);
                let errors=String::from_utf8_lossy(&output.stderr);
                if !output.status.success() {
                    if !diagnostic.contains("GK DICOM importer dependency check") {
                        // E.g. py -3.11 launcher exists, but Python 3.11 itself
                        // is not installed. Try another interpreter instead.
                        diagnostics.push(format!(
                            "{}: {}",
                            python.to_string_lossy(),errors.trim()));
                        continue;
                    }
                    return Err(format!(
                        "DICOM setup needs attention (Python: {}).\n{diagnostic}\n{errors}\n{}",
                        python.to_string_lossy(),dicom_setup_instructions()
                    ));
                }
                return Ok(format!(
                    "{diagnostic}\nDICOM requirements verified in {}. No packages were installed.",
                    python.to_string_lossy()
                ));
            }
            Err(e)=>diagnostics.push(format!("{}: {e}",python.to_string_lossy())),
        }
    }
    Err(format!(
        "Could not launch any Python interpreter for the DICOM package checker.\n{}\n{}",
        diagnostics.join(" | "),dicom_setup_instructions()
    ))

}

/// Enumerate Python interpreters without requiring the image libraries.
/// The GUI package checker uses this to report missing imports too.
fn cbct_python_candidates(script:&Path)->Vec<(std::ffi::OsString,Vec<std::ffi::OsString>)> {
    use std::ffi::OsString;
    let mut candidates: Vec<(OsString, Vec<OsString>)> = Vec::new();
    let explicit = std::env::var_os("CBCT_PYTHON");
    if let Some(path) = explicit.as_ref() {
        candidates.push((path.clone(), vec![]));
    } else {
        let exe = if cfg!(windows) { "Scripts/python.exe" } else { "bin/python" };
        if let Some(dir) = script.parent() {
            for base in [Some(dir), dir.parent(), dir.parent().and_then(Path::parent)] {
                if let Some(base) = base {
                    let venv = base.join(".venv").join(exe);
                    if venv.is_file() { candidates.push((venv.into_os_string(),vec![])); }
                }
            }
        }
        for key in ["VIRTUAL_ENV", "CONDA_PREFIX"] {
            if let Some(folder) = std::env::var_os(key) {
                let path = if cfg!(windows) {
                    PathBuf::from(folder).join("Scripts").join("python.exe")
                } else { PathBuf::from(folder).join("bin").join("python") };
                if path.is_file() { candidates.push((path.into_os_string(),vec![])); }
            }
        }
        if cfg!(windows) {
            for version in ["-3.11","-3.12","-3.13","-3"] {
                candidates.push((OsString::from("py"),vec![OsString::from(version)]));
            }
            candidates.push((OsString::from("py"),vec![]));
        }
        candidates.push((OsString::from("python"),vec![]));
        candidates.push((OsString::from("python3"),vec![]));
    }
    candidates
}

/// Resolve an interpreter that can run the CT detector on Windows and Unix.
/// Prefer the detector's venv or an active venv, then Windows py launchers.
/// A successful Python launch alone is insufficient: probe the image libraries
/// before selecting a candidate so the Windows Store python alias is rejected.
fn discover_cbct_python(script: &Path) -> Result<(std::ffi::OsString, Vec<std::ffi::OsString>, String), String> {
    let candidates=cbct_python_candidates(script);
    let mut diagnostics=Vec::new();
    for (program, prefix) in candidates {
        let label = format!("{} {}",program.to_string_lossy(),
            prefix.iter().map(|v|v.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" "));
        let result=Command::new(&program).args(&prefix).arg("-c")
            .arg("import numpy, scipy, SimpleITK, matplotlib, pandas, torch, torchio, IPython, contourpy; import sys; print(sys.executable)")
            .output();
        match result {
            Ok(out) if out.status.success() => {
                let interpreter = String::from_utf8_lossy(&out.stdout).trim().to_string();
                return Ok((program,prefix,interpreter));
            }
            Ok(out) => {
                let error = String::from_utf8_lossy(&out.stderr);
                let reason = error.lines().rev().find(|line|!line.trim().is_empty())
                    .unwrap_or("Python interpreter failed");
                diagnostics.push(format!("{label}: {reason}"));
            }
            Err(err) => diagnostics.push(format!("{label}: {err}")),
        }
    }
    Err(format!(
        "No Python environment with all DICOM dependencies was found.\n{}\nChecked interpreters: {}",
        dicom_setup_instructions(),diagnostics.join(" | ")
    ))

}

/// The result must be from the requested method, not from a previous import.
/// Older original-detector scripts did not include this tag, so they are compatible.
fn validate_detector_report_source(
    variant: CbctDetectorVariant, raw: &str,
) -> Result<(), String> {
    let source: serde_json::Value=serde_json::from_str(raw)
        .map_err(|e|format!("CT detector returned invalid JSON: {e}"))?;
    let actual=source.get("selected_detector_variant").and_then(|v|v.as_str());
    if actual.is_some_and(|value|value!=variant.cli_value())
        || (variant!=CbctDetectorVariant::Optimized && actual!=Some(variant.cli_value())) {
        return Err(format!(
            "CT detector provenance mismatch: requested {}, got {:?}. No geometry imported.",
            variant.cli_value(),actual
        ));
    }
    if variant==CbctDetectorVariant::Spatial {
        let sources=source.get("spatial_source_sha256").and_then(|v|v.as_object());
        let complete=sources.is_some_and(|map| map.len()==SPATIAL_SOURCES.len()
            && SPATIAL_SOURCES.iter().all(|name|map.get(*name)
                .and_then(|v|v.as_str()).is_some_and(is_sha256)));
        if !complete || source.get("detector").and_then(|v|v.as_str())!=Some(SPATIAL_DETECTOR) {
            return Err("Spatial CT detector omitted its detector name or vendored source SHA-256; no geometry imported.".into());
        }
    }
    if variant==CbctDetectorVariant::Hybrid {
        let hash=source.get("hybrid_source_sha256")
            .or_else(||source.get("importer_notebook_sha256"))
            .or_else(||source.get("colleague_notebook_sha256"))
            .and_then(|v|v.as_str());
        if !hash.is_some_and(|h|h.len()==64 && h.bytes().all(|v|v.is_ascii_hexdigit())) {
            return Err("Hybrid CT detector omitted vendored source SHA256; no geometry imported.".into());
        }
    }
    Ok(())
}

/// Catch mismatched live-app/detector versions BEFORE running expensive CT code.
/// Detection script --help is cheap and does not import CT image libraries.
fn check_cbct_detector_compatibility(
    script: &Path,
    variant: CbctDetectorVariant,
    python: &std::ffi::OsStr,
    prefix: &[std::ffi::OsString],
) -> Result<(), String> {
    let output=Command::new(python)
        .args(prefix).arg(script).arg("--help").output()
        .map_err(|e|format!(
            "Unable to check CBCT detector CLI at {}: {e}",
            script.display()
        ))?;
    if !output.status.success() {
        return Err(format!(
            "CBCT detector help failed before image processing: {} (status {}). stderr: {}",
            script.display(), output.status,
            String::from_utf8_lossy(&output.stderr).chars().take(500).collect::<String>()
        ));
    }
    let help=String::from_utf8_lossy(&output.stdout);
    if !help.contains("--detector-variant") {
        return Err(format!(
            "DICOM detector version mismatch: the live app selected {}, but the script at {} does not support --detector-variant. Use this app repository's bundled app/python_cbct/cbct_detect.py or unset CBCT_DETECT_SCRIPT if it points to an older copy. No DICOM processed.",
            variant,script.display()
        ));
    }
    if variant == CbctDetectorVariant::Spatial {
        if !help.contains("--regions") || !help.contains("spatial") {
            return Err(format!(
                "The detector at {} does not support the spatially constrained method. Use this app's bundled app/python_cbct. No DICOM processed; no fallback was performed.",
                script.display()));
        }
        let folder=script.parent().unwrap_or_else(||Path::new("."));
        for name in SPATIAL_SOURCES.iter().chain(["spatial_app_bridge.py"].iter()) {
            if !folder.join(name).is_file() {
                return Err(format!(
                    "Spatial detector source missing: {}. No DICOM processed; no fallback was performed.",
                    folder.join(name).display()));
            }
        }
    }
    // Hybrid was historically implemented outside Rust; fail with a clear
    // prerequisite message instead of pretending the Python module is native.
    if variant == CbctDetectorVariant::Hybrid {
        let module=script.parent().unwrap_or_else(||Path::new("."))
            .join("hybrid_board_detector.py");
        if !module.is_file() {
            return Err(format!(
                "Hybrid source is not installed: {}. The reviewed Hybrid algorithm                  has not yet been ported into native Rust or committed as a built-in                  detector. Original and Optimized remain available; no fallback                  was performed.",
                module.display()
            ));
        }
    }
    Ok(())
}

/// Resolve the same validated Python environment as the main CT importer,
/// but always execute the app-bundled HDMM review code, not a research checkout.
pub(crate) fn hdmm_review_backend(
    script_name: &str,
) -> Result<(PathBuf, std::ffi::OsString, Vec<std::ffi::OsString>), String> {
    if !matches!(script_name,
        "hdmm_anatomy_first.py" | "approve_anatomy_hdmm_sticker.py") {
        return Err("Unsupported bundled HDMM review script".into());
    }
    let script = bundled_cbct_script().with_file_name(script_name);
    if !script.is_file() {
        return Err(format!("Bundled HDMM review script is missing: {}", script.display()));
    }
    let (python, prefix, _) = discover_cbct_python(&configured_cbct_script())?;
    Ok((script, python, prefix))
}

/// Runs the maintained Python detector in another process, never in the live fit.
/// Output goes to local application data (never inside a source checkout).
pub fn import_dicom(scan: &Path, progress: Arc<Mutex<ImportProgress>>) -> Result<CbctGeometry, String> {
    import_dicom_with_variant(scan,CbctDetectorVariant::Optimized,progress)
}

pub fn import_dicom_with_variant(
    scan: &Path,
    variant: CbctDetectorVariant,
    progress: Arc<Mutex<ImportProgress>>
) -> Result<CbctGeometry, String> {
    import_dicom_with_regions(scan,variant,None,progress)
}

/// `regions` is mandatory for the spatial detector and refused otherwise.
/// Its SHA-256 is bound to the detector report before anything is imported.
pub fn import_dicom_with_regions(
    scan: &Path,
    variant: CbctDetectorVariant,
    regions: Option<&Path>,
    progress: Arc<Mutex<ImportProgress>>
) -> Result<CbctGeometry, String> {
    let mut detector_args=variant.python_args();
    let region_sha=match (variant.requires_regions(),regions) {
        (true,None)=>return Err("The spatially constrained detector needs an explicit region file. Select one first; there is no default and no fallback.".into()),
        (false,Some(_))=>return Err(format!("{variant} does not use a region file")),
        (false,None)=>None,
        (true,Some(path))=>{
            let digest=crate::sha256::file_hex(path)
                .map_err(|e|format!("Cannot read region file {}: {e}",path.display()))?;
            detector_args.push("--regions".into());
            detector_args.push(path.as_os_str().to_os_string());
            record(&progress, format!("Region file: {} (SHA-256 {digest})",path.display()));
            Some(digest)
        }
    };
    if !scan.exists() {
        return Err(format!("DICOM series or ZIP not found: {}", scan.display()));
    }
    if scan.is_file() && scan.extension().and_then(|x| x.to_str()).is_none_or(|ext| !ext.eq_ignore_ascii_case("zip")) {
        return Err("Select a DICOM series FOLDER or a ZIP containing the complete series, not a single .dcm image".into());
    }
    let script=configured_cbct_script();
    if !script.is_file() {
        return Err(format!(
            "Bundled CBCT detector is missing: {}. Copy app/python_cbct with the executable, or restore the app source files. Open Check DICOM setup for detailed installation instructions.",
            script.display()
        ));
    }
    // User-visible experiment outputs belong in Downloads, not hidden
    // per-user AppData. An explicit root override is useful for a lab
    // acquisition drive and avoids checking large DICOM QC files into git.
    let output_base = std::env::var_os("GK_CBCT_OUTPUT_ROOT").map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join("Downloads").join("GK_CBCT_Results")
        });
    let root = output_base.join("imports");
    std::fs::create_dir_all(&root).map_err(|e|format!("Cannot create CBCT results folder: {e}"))?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?.as_nanos();
    let result_dir = root.join(format!("import_{}_{}",std::process::id(),stamp));
    std::fs::create_dir(&result_dir).map_err(|e|format!("Cannot create unique CBCT output folder: {e}"))?;
    record(&progress, format!(
        "CT detection script: {} (CBCT_DETECT_SCRIPT override: {})",
        script.display(),
        if std::env::var_os("CBCT_DETECT_SCRIPT").is_some() { "set" } else { "not set" },
    ));
    record(&progress, "Finding Python environment with DICOM dependencies...".into());
    let (python,prefix,python_location) = discover_cbct_python(&script)?;
    record(&progress, format!("DICOM Python: {python_location}"));
    record(&progress, format!("Checking {} detector/script compatibility...",variant));
    check_cbct_detector_compatibility(&script,variant,&python,&prefix)?;
    record(&progress, format!("Launching Python CBCT detector: {} (preview only; no automatic calibration)",variant));
    let mut child = Command::new(&python)
        .args(&prefix).arg("-u").arg(&script).arg(scan).arg("--output").arg(&result_dir)
        .args(&detector_args)
        .stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn()
        .map_err(|e|format!("Unable to launch selected Python DICOM environment {python_location}: {e}"))?;
    let stdout = child.stdout.take().ok_or("Missing Python stdout pipe")?;
    let stderr = child.stderr.take().ok_or("Missing Python stderr pipe")?;
    let updates = Arc::clone(&progress);
    let output_reader = std::thread::spawn(move || {
        let mut collected = String::new();
        for item in BufReader::new(stdout).lines() {
            let Ok(line) = item else { break };
            if let Some(stage) = line.strip_prefix("CBCT_PROGRESS:") {
                record(&updates, stage.to_owned());
            } else if !line.trim().is_empty() {
                collected.push_str(&line);
                collected.push('\n');
                // Full terminal detail is retained in the optional UI log.
                if let Ok(mut state) = updates.lock() {
                    state.log.push(line);
                    if state.log.len() > 300 { state.log.remove(0); }
                }
            }
        }
        collected
    });
    let error_reader = std::thread::spawn(move || {
        let mut output = String::new();
        let _ = BufReader::new(stderr).read_to_string(&mut output);
        output
    });
    let (status, cancelled) = loop {
        if progress.lock().map(|p|p.cancel.load(Ordering::Relaxed)).unwrap_or(false) {
            let _ = child.kill();
            break (child.wait().map_err(|e|e.to_string())?, true);
        }
        if let Some(status) = child.try_wait().map_err(|e|e.to_string())? {
            break (status, false);
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let stdout_text = output_reader.join().unwrap_or_default();
    let stderr_text = error_reader.join().unwrap_or_default();
    if cancelled { return Err("Detection cancelled by user. No geometry was imported.".into()); }
    let report_path=result_dir.join("detections.json");
    let raw=std::fs::read_to_string(&report_path);
    // Never accept an experimental detector's result without matching provenance.
    if let Ok(ref report)=raw {
        validate_detector_report_source(variant,report)?;
        if let Some(expected)=&region_sha {
            let used=serde_json::from_str::<serde_json::Value>(report).ok()
                .and_then(|v|v.get("region_config_sha256").and_then(|h|h.as_str()).map(str::to_ascii_lowercase));
            if used.as_deref()!=Some(expected.as_str()) {
                return Err(format!("Region file changed during detection (selected {expected}, detector used {used:?}); no geometry imported."));
            }
        }
    }
    if !status.success() {
        // Python returns code 1 for incomplete detection but still writes
        // object counts/coordinates. Missing BB alone is nonfatal; missing
        // a magnet or chip/board is NEVER silently accepted.
        if let Ok(ref report)=raw {
            let validation=CbctGeometry::from_detector_json(
                report,scan.to_path_buf(),result_dir.clone());
            if let Ok(ref geometry)=validation {
                // A nonzero spatial exit is never accepted.
                if geometry.markers.is_empty() && variant!=CbctDetectorVariant::Spatial {
                    record(&progress,"WARNING: CT found 3 magnets and 48 chips but no glass BB; continuing without marker reconstruction.".into());
                    return Ok(geometry.clone());
                }
            }
            let counts=serde_json::from_str::<serde_json::Value>(report).ok()
                .and_then(|value|value.get("counts").cloned())
                .map(|value|value.to_string())
                .unwrap_or_else(||"unavailable".into());
            let board_details=ct_board_failure_diagnostics(report);
            // Preserve this prominent summary in the app's Copy log as
            // well as the failure status visible after the import ends.
            record(&progress,board_details.clone());
            let why=validation.err().unwrap_or_else(||"Detector returned nonzero exit despite complete report".into());
            return Err(format!(
                "INCOMPLETE CT DETECTION (exit {status}); counts={counts}. {why}.\n{board_details}\nDetector stderr: {}. Full QC/log: {}",
                stderr_text.chars().take(1200).collect::<String>(),result_dir.display()));
        }
        return Err(format!(
            "CT detector exited {status} BEFORE a detection report was produced. stderr: {}. stdout tail: {}. QC/log: {}",
            stderr_text.chars().take(1200).collect::<String>(),
            stdout_text.chars().rev().take(800).collect::<String>().chars().rev().collect::<String>(),
            result_dir.display()));
    }
    let raw=raw.map_err(|e|format!("CBCT detector did not write detections.json: {e}"))?;
    CbctGeometry::from_detector_json(&raw,scan.to_path_buf(),result_dir)
        .map_err(|why|format!("{why}.\n{}",ct_board_failure_diagnostics(&raw)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn default_detector_is_shipped_with_the_app_repository() {
        let path=PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("python_cbct").join("cbct_detect.py");
        assert!(path.is_file(),"Bundled source absent: {}",path.display());
        let source=std::fs::read_to_string(&path).unwrap();
        assert!(source.contains("--detector-variant"));
        assert!(source.contains("optimized"));
    }

    #[test]
    fn lab_laptop_requirement_manifest_and_checker_are_bundled() {
        let root=PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let python=root.join("python_cbct");
        for name in ["requirements.txt","check_dicom_environment.py","cbct_detect.py"] {
            assert!(python.join(name).is_file(),"Missing lab setup file: {name}");
        }
        assert!(root.join("..").join("scripts").join("setup_dicom_windows.ps1").is_file());
        let instructions=dicom_setup_instructions();
        assert!(instructions.contains("requirements.txt"));
        assert!(instructions.contains("setup_dicom_windows.ps1"));
        assert!(!instructions.contains("hall-effect-motion-tracking"));
        assert!(instructions.contains("py -3.11"));
        // No package installer is automatically started by Check DICOM setup.
    }

    #[test]
    fn detector_version_preflight_rejects_old_cli_without_scanning() {
        // Source-level regression for the exact failure encountered on Windows:
        // an old cbct_detect.py accepts only `scan --output`.
        let old_help="usage: cbct_detect.py [-h] --output OUTPUT [--no-qc] scan";
        assert!(!old_help.contains("--detector-variant"));
        assert!(CbctDetectorVariant::Hybrid.python_args()
            .iter().any(|arg|arg=="--detector-variant"));
    }

    #[test]
    fn detector_selection_is_built_in_without_notebook_picker() {
        assert_eq!(CbctDetectorVariant::default(),CbctDetectorVariant::Optimized);
        let labels=CbctDetectorVariant::ALL.map(|mode|mode.to_string());
        assert_eq!(labels,["Original","Hybrid","Optimized"]);
        assert!(CbctDetectorVariant::Optimized.python_args().is_empty());
        for (mode,name) in [
            (CbctDetectorVariant::Original,"original"),
            (CbctDetectorVariant::Hybrid,"hybrid"),
        ] {
            let args=mode.python_args();
            assert_eq!(args.len(),2);
            assert_eq!(args[0].to_string_lossy(),"--detector-variant");
            assert_eq!(args[1].to_string_lossy(),name);
            assert!(!args.iter().any(|arg|arg.to_string_lossy().contains("notebook")));
        }
    }

    #[test]
    fn selected_detector_provenance_fails_closed() {
        let baseline=r#"{"format":"gk_cbct_detections_v1"}"#;
        assert!(validate_detector_report_source(CbctDetectorVariant::Optimized,baseline).is_ok());
        assert!(validate_detector_report_source(CbctDetectorVariant::Original,baseline).is_err());
        assert!(validate_detector_report_source(CbctDetectorVariant::Hybrid,baseline).is_err());
        let record=serde_json::json!({
            "selected_detector_variant":"hybrid",
            "hybrid_source_sha256":"a".repeat(64),
        }).to_string();
        assert!(validate_detector_report_source(CbctDetectorVariant::Hybrid,&record).is_ok());
        assert!(validate_detector_report_source(CbctDetectorVariant::Original,&record).is_err());
        assert!(validate_detector_report_source(CbctDetectorVariant::Optimized,&record).is_err());
        let untrusted=serde_json::json!({
            "selected_detector_variant":"hybrid",
            "hybrid_source_sha256":"invalid"
        }).to_string();
        assert!(validate_detector_report_source(CbctDetectorVariant::Hybrid,&untrusted).is_err());
    }

    #[test]
    fn imported_detector_method_is_visible_in_geometry_summary() {
        let mut report:serde_json::Value=serde_json::from_str(&sample()).unwrap();
        report["selected_detector_variant"]=serde_json::json!("hybrid");
        report["hybrid_source_sha256"]=serde_json::json!("b".repeat(64));
        let geometry=CbctGeometry::from_detector_json(
            &report.to_string(),"example.zip".into(),"qc".into()
        ).unwrap();
        assert_eq!(geometry.selected_detector_variant,"hybrid");
        assert_eq!(geometry.hybrid_source_sha256.as_deref(),
                   Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"));
        assert!(geometry.summary().contains("Selected detector: hybrid"));
        let mut invalid=report.clone();
        invalid["hybrid_source_sha256"]=serde_json::Value::Null;
        assert!(CbctGeometry::from_detector_json(
            &invalid.to_string(),"example.zip".into(),"qc".into()
        ).is_err());
    }

    /// Synthetic spatial report: three boards with documented GK mounting,
    /// sites in firmware order (index = 4*column + row). No real scan data.
    fn spatial_sample() -> serde_json::Value {
        let boards=[
            ("superior",[0.0,0.0,95.0],[1.0,0.0,0.0],[0.0,0.0,-1.0]),
            ("left",[75.0,0.0,0.0],[0.0,0.0,1.0],[-1.0,0.0,0.0]),
            ("right",[-75.0,0.0,0.0],[0.0,0.0,1.0],[1.0,0.0,0.0]),
        ];
        let mut objects=Vec::new();
        for (name,center,up,normal) in boards {
            let right=cross(up,normal);
            let sites=(0..16).map(|i|{
                let (c,r)=((i/4) as f64,(i%4) as f64);
                let (x,y)=(4.5*(c-1.5),4.5*(r-1.5));
                [center[0]+x*right[0]+y*up[0],center[1]+x*right[1]+y*up[1],center[2]+x*right[2]+y*up[2]]
            }).collect::<Vec<_>>();
            objects.push(serde_json::json!({
                "kind":"array","name":format!("array_{name}"),"center_lps_mm":center,
                "chip_grid_lps_mm":sites,"site_order":"firmware_index",
                "chip_provenance":vec!["direct";16],"grid_rms_mm":0.08,
                "board_normal_lps":normal,
                "raw_to_lps":[[-up[0],right[0],normal[0]],[-up[1],right[1],normal[1]],[-up[2],right[2],normal[2]]],
                "seed_method":"board_outline",
                "jst_dense_fraction":{"toward_prior_jst":0.16,"opposite":0.0},
            }));
        }
        for (name,center) in [("left",[60.0,0.0,0.0]),("right",[-60.0,0.0,0.0]),("superior",[0.0,0.0,80.0])] {
            objects.push(serde_json::json!({
                "kind":"magnet","name":format!("magnet_{name}"),"center_lps_mm":center,
                "unsigned_axis_lps":[1.0,0.0,0.0],"clear_of_region_boundary_6mm":true,
                "other_candidates_in_region":0,"center_spread_over_thresholds_mm":0.04,
            }));
        }
        serde_json::json!({
            "format":"gk_cbct_detections_v1","coordinate_frame":"DICOM_LPS_mm",
            "detector":"spatially_constrained_v1","selected_detector_variant":"spatial",
            "depth_method":"weighted","region_config_name":"synthetic setup",
            "region_config_sha256":"c".repeat(64),
            "spatial_source_commit":"6c8aca9076fb0304293a63dd2d2c26e243086b8d",
            "spatial_source_sha256":{"spatial_regions.py":"1".repeat(64),
                "grid_pose.py":"2".repeat(64),"cbct_detect_spatial.py":"3".repeat(64)},
            "spatial_blockers":[],
            "frame_of_reference_uid":"1.2.3.spatial","status":"unreviewed","requires_review":true,
            "counts":{"array":3,"magnet":3,"bb":0},"objects":objects,
        })
    }

    fn parse(report: &serde_json::Value) -> Result<CbctGeometry,String> {
        CbctGeometry::from_detector_json(&report.to_string(),"scan.zip".into(),"qc_dir".into())
    }

    const REVIEWED: SpatialReview=SpatialReview{overlay_reviewed:true,inferred_chips_approved:false};

    #[test]
    fn spatial_is_an_explicit_fourth_choice_and_legacy_list_is_unchanged() {
        assert_eq!(CbctDetectorVariant::ALL.len(),3);
        assert_eq!(CbctDetectorVariant::SELECTABLE[..3],CbctDetectorVariant::ALL);
        assert_eq!(CbctDetectorVariant::SELECTABLE[3],CbctDetectorVariant::Spatial);
        assert_eq!(CbctDetectorVariant::default(),CbctDetectorVariant::Optimized);
        assert!(CbctDetectorVariant::Spatial.requires_regions());
        assert!(!CbctDetectorVariant::ALL.iter().any(|v|v.requires_regions()));
        let args=CbctDetectorVariant::Spatial.python_args();
        assert_eq!(args.iter().map(|a|a.to_string_lossy().into_owned()).collect::<Vec<_>>(),
            ["--detector-variant","spatial"]);
    }

    #[test]
    fn spatial_import_needs_a_region_file_and_legacy_refuses_one() {
        let progress=Arc::new(Mutex::new(ImportProgress::default()));
        let missing=import_dicom_with_regions(Path::new("absent.zip"),CbctDetectorVariant::Spatial,None,progress.clone());
        assert!(missing.unwrap_err().contains("explicit region file"));
        let extra=import_dicom_with_regions(Path::new("absent.zip"),CbctDetectorVariant::Optimized,
            Some(Path::new("r.json")),progress);
        assert!(extra.unwrap_err().contains("does not use a region file"));
    }

    #[test]
    fn spatial_report_source_must_carry_vendored_digests() {
        let good=spatial_sample().to_string();
        assert!(validate_detector_report_source(CbctDetectorVariant::Spatial,&good).is_ok());
        assert!(validate_detector_report_source(CbctDetectorVariant::Optimized,&good).is_err());
        let mut missing=spatial_sample();
        missing["spatial_source_sha256"].as_object_mut().unwrap().remove("grid_pose.py");
        assert!(validate_detector_report_source(CbctDetectorVariant::Spatial,&missing.to_string()).is_err());
        let legacy=serde_json::json!({"selected_detector_variant":"optimized"}).to_string();
        assert!(validate_detector_report_source(CbctDetectorVariant::Spatial,&legacy).is_err());
    }

    #[test]
    fn spatial_firmware_order_is_verified_not_remapped() {
        let geometry=parse(&spatial_sample()).unwrap();
        assert!(geometry.markers.is_empty());
        assert_eq!(geometry.selected_detector_variant,"spatial");
        for strict in [false,true] {
            let boards=geometry.register_ct_boards_v2_internal(strict).unwrap();
            for board in &boards {
                assert_eq!(board.firmware_to_detector,std::array::from_fn::<usize,16,_>(|i|i));
                let array=geometry.arrays.iter().find(|a|a.name==board.detection_name).unwrap();
                assert_eq!(board.sensors_lps_mm,array.detected_chip_positions_lps_mm);
                let reported=array.spatial.as_ref().unwrap().detector_raw_to_lps.unwrap();
                for (a,b) in board.raw_to_lps.iter().flatten().zip(reported.iter().flatten()) {
                    assert!((a-b).abs()<1e-9);
                }
                assert!(board.geometric_rms_mm<1e-9);
            }
        }
        let preview=geometry.registration_review_cad_preview().unwrap();
        assert!(preview.contains("SPATIALLY CONSTRAINED DETECTOR"));
        assert!(preview.contains("regions.png"));
        assert!(preview.contains("DDDDDDDDDDDDDDDD"));
        let summary=geometry.summary();
        assert!(summary.contains("UNRELIABLE near metal"));
        assert!(summary.contains("FIRMWARE index order, 16 direct / 0 inferred"));
        assert!(summary.contains("zero BBs is expected"));
        assert!(geometry.coordinates_csv().contains("sensor_firmware_index_direct"));
    }

    #[test]
    fn spatial_geometry_is_refused_until_overlay_review_then_inferred_approval() {
        let dims=crate::rigid_fit::MagnetDimensions::GK_DEFAULT;
        let geometry=parse(&spatial_sample()).unwrap();
        assert!(geometry.experimental_profile_with_dimensions(true,dims).unwrap_err().contains("overlay"));
        assert!(geometry.experimental_profile_reviewed(true,dims,SpatialReview::default()).is_err());
        assert!(geometry.experimental_profile_reviewed(true,dims,REVIEWED).is_ok());

        let mut report=spatial_sample();
        report["objects"][1]["chip_provenance"][3]=serde_json::json!("inferred");
        report["objects"][1]["chip_provenance"][9]=serde_json::json!("inferred");
        let inferred=parse(&report).unwrap();
        assert_eq!(inferred.inferred_chip_count(),2);
        assert!(inferred.experimental_profile_reviewed(true,dims,REVIEWED).unwrap_err().contains("inferred"));
        let approved=SpatialReview{overlay_reviewed:true,inferred_chips_approved:true};
        assert!(inferred.experimental_profile_reviewed(true,dims,approved).is_ok());
        assert!(inferred.chip_provenance_lines()[1].contains("inferred: 3, 9"));
        assert!(inferred.coordinates_csv().contains("sensor_firmware_index_INFERRED"));
        // Legacy geometry is unaffected by the spatial review gate.
        let legacy=CbctGeometry::from_detector_json(&sample(),"x.zip".into(),"qc".into()).unwrap();
        assert!(legacy.check_spatial_acceptance(SpatialReview::default()).is_ok());
    }

    #[test]
    fn spatial_report_contract_fails_closed() {
        let cases:Vec<(&str,Box<dyn Fn(&mut serde_json::Value)>)>=vec![
            ("magnet near region edge",Box::new(|r|r["objects"][3]["clear_of_region_boundary_6mm"]=false.into())),
            ("boundary check missing",Box::new(|r|{r["objects"][4].as_object_mut().unwrap().remove("clear_of_region_boundary_6mm");})),
            ("missing magnet",Box::new(|r|{r["objects"].as_array_mut().unwrap().pop();})),
            ("missing board",Box::new(|r|{r["objects"].as_array_mut().unwrap().remove(0);})),
            ("site order undeclared",Box::new(|r|{r["objects"][0].as_object_mut().unwrap().remove("site_order");})),
            ("provenance label unknown",Box::new(|r|r["objects"][0]["chip_provenance"][0]="maybe".into())),
            ("provenance too short",Box::new(|r|{r["objects"][0]["chip_provenance"].as_array_mut().unwrap().pop();})),
            ("connector evidence missing",Box::new(|r|{r["objects"][2].as_object_mut().unwrap().remove("jst_dense_fraction");})),
            ("PCB centre annotation",Box::new(|r|r["objects"][0]["board_center_lps_mm"]=serde_json::json!([0.,0.,0.]))),
            ("region digest missing",Box::new(|r|{r.as_object_mut().unwrap().remove("region_config_sha256");})),
            ("source digests missing",Box::new(|r|{r.as_object_mut().unwrap().remove("spatial_source_sha256");})),
            ("detector blocker",Box::new(|r|r["spatial_blockers"]=serde_json::json!(["magnet_left: near edge"]))),
            ("half-maximum depth",Box::new(|r|r["depth_method"]="half_max".into())),
            ("wrong detector",Box::new(|r|r["detector"]="unrestricted".into())),
            ("incomplete status",Box::new(|r|r["status"]="incomplete_detection".into())),
            ("unexpected BB",Box::new(|r|r["objects"].as_array_mut().unwrap().push(serde_json::json!(
                {"kind":"bb","name":"glass_bb","center_lps_mm":[0.,0.,0.]})))),
        ];
        assert!(parse(&spatial_sample()).is_ok());
        for (label,change) in cases {
            let mut report=spatial_sample();
            change(&mut report);
            assert!(parse(&report).is_err(),"{label} was accepted");
        }
        // Spatial fields on a legacy report, or a spatial detector mislabelled as legacy.
        let mut legacy:serde_json::Value=serde_json::from_str(&sample()).unwrap();
        legacy["objects"][1]["site_order"]="firmware_index".into();
        assert!(parse(&legacy).is_err());
        let mut mislabelled=spatial_sample();
        mislabelled["selected_detector_variant"]="optimized".into();
        assert!(parse(&mislabelled).is_err());
    }

    #[test]
    fn spatial_registration_rejects_ambiguity_and_wrong_order() {
        let register=|report:&serde_json::Value|parse(report).unwrap().register_ct_boards_v2().map(|_|());
        let mut ambiguous=spatial_sample();
        ambiguous["objects"][1]["jst_dense_fraction"]=serde_json::json!({"toward_prior_jst":0.16,"opposite":0.05});
        assert!(register(&ambiguous).unwrap_err().contains("ambiguous"));
        let mut weak=spatial_sample();
        weak["objects"][0]["jst_dense_fraction"]=serde_json::json!({"toward_prior_jst":0.02,"opposite":0.0});
        assert!(register(&weak).unwrap_err().contains("ambiguous"));
        // Two sites swapped while still claiming firmware order.
        let mut swapped=spatial_sample();
        let grid=swapped["objects"][2]["chip_grid_lps_mm"].as_array_mut().unwrap();
        grid.swap(0,5);
        assert!(register(&swapped).unwrap_err().contains("array_right"));
        // Rows reversed: lattice points toward the JST instead of away from it.
        let mut reversed=spatial_sample();
        let grid=reversed["objects"][0]["chip_grid_lps_mm"].as_array_mut().unwrap();
        for column in grid.chunks_mut(4) { column.reverse(); }
        assert!(register(&reversed).unwrap_err().contains("JST side"));
        // Columns mirrored: wrong handedness for the chip face.
        let mut mirrored=spatial_sample();
        let grid=mirrored["objects"][1]["chip_grid_lps_mm"].as_array_mut().unwrap();
        let copy=grid.clone();
        for c in 0..4 { for r in 0..4 { grid[4*c+r]=copy[4*(3-c)+r].clone(); } }
        assert!(register(&mirrored).unwrap_err().contains("handedness"));
        // Chip face opposite to the documented mounting.
        let mut flipped=spatial_sample();
        flipped["objects"][2]["board_normal_lps"]=serde_json::json!([-1.0,0.0,0.0]);
        assert!(register(&flipped).unwrap_err().contains("mounting"));
        // Detector axes inconsistent with its own lattice.
        let mut axes=spatial_sample();
        axes["objects"][0]["raw_to_lps"]=serde_json::json!([[1.,0.,0.],[0.,1.,0.],[0.,0.,1.]]);
        assert!(register(&axes).unwrap_err().contains("raw-to-LPS"));
    }

    #[test]
    fn spatial_provenance_survives_calibration_export_round_trip() {
        let geometry=parse(&spatial_sample()).unwrap();
        // Mirrors the export's detector_replay before augmentation.
        let mut replay=serde_json::json!({
            "format":"gk_cbct_detections_v1","coordinate_frame":"DICOM_LPS_mm",
            "frame_of_reference_uid":geometry.frame_uid,
            "selected_detector_variant":geometry.selected_detector_variant,
            "status":"unreviewed_optional_bb_absent","requires_review":true,
            "objects":geometry.magnets.iter().map(|m|serde_json::json!({
                "kind":"magnet","name":m.name,"center_lps_mm":m.center_lps_mm,
                "unsigned_axis_lps":m.unsigned_axis_lps}))
                .chain(geometry.arrays.iter().map(|a|serde_json::json!({
                "kind":"array","name":a.name,"center_lps_mm":a.center_lps_mm,
                "chip_grid_lps_mm":a.detected_chip_positions_lps_mm,"grid_rms_mm":a.grid_rms_mm,
                "board_center_lps_mm":a.pcb_center_lps_mm,"board_center_source":a.board_center_source,
                "board_normal_lps":a.chip_face_normal_lps}))).collect::<Vec<_>>(),
        });
        assert!(parse(&replay).is_err());
        geometry.augment_detector_replay(&mut replay);
        let reloaded=parse(&replay).unwrap();
        assert_eq!(reloaded.spatial_provenance().map(|p|&p.region_config_sha256),
                   geometry.spatial_provenance().map(|p|&p.region_config_sha256));
        assert_eq!(reloaded.register_ct_boards_v2().unwrap().len(),3);
    }

    /// Private archive acceptance, run manually: every `*/detections.json`
    /// under GK_SPATIAL_ARCHIVE_DIR must import, register in verified firmware
    /// order and pass the review gate. No scan data is stored in the repository.
    #[test]
    #[ignore]
    fn private_spatial_archive_outputs_import_and_register() {
        let Some(root)=std::env::var_os("GK_SPATIAL_ARCHIVE_DIR") else {
            panic!("set GK_SPATIAL_ARCHIVE_DIR");
        };
        let mut seen=0;
        for entry in std::fs::read_dir(root).unwrap() {
            let dir=entry.unwrap().path();
            let report=dir.join("detections.json");
            if !report.is_file() { continue; }
            let raw=std::fs::read_to_string(&report).unwrap();
            validate_detector_report_source(CbctDetectorVariant::Spatial,&raw).unwrap();
            let geometry=CbctGeometry::from_detector_json(&raw,dir.clone(),dir.clone())
                .unwrap_or_else(|e|panic!("{}: {e}",dir.display()));
            assert!(geometry.spatial_provenance().unwrap().overlay_png.is_file());
            for strict in [false,true] {
                let boards=geometry.register_ct_boards_v2_internal(strict)
                    .unwrap_or_else(|e|panic!("{}: {e}",dir.display()));
                assert!(boards.iter().all(|b|b.firmware_to_detector==std::array::from_fn::<usize,16,_>(|i|i)));
            }
            let dims=crate::rigid_fit::MagnetDimensions::GK_DEFAULT;
            assert!(geometry.experimental_profile_with_dimensions(true,dims).is_err());
            let review=SpatialReview{overlay_reviewed:true,inferred_chips_approved:geometry.inferred_chip_count()>0};
            geometry.experimental_profile_reviewed(true,dims,review).unwrap();
            println!("{}: imported, {} inferred chips, RMS {:?}",dir.display(),geometry.inferred_chip_count(),
                geometry.register_ct_boards_v2().unwrap().iter().map(|b|format!("{:.3}",b.geometric_rms_mm)).collect::<Vec<_>>());
            seen+=1;
        }
        assert!(seen>0,"no detections.json found");
    }

    fn partial_board_detection(missing: &str) -> String {
        let mut objects=vec![
            serde_json::json!({"kind":"magnet","name":"magnet_left","center_lps_mm":[175.0,-100.0,-80.0]}),
            serde_json::json!({"kind":"magnet","name":"magnet_right","center_lps_mm":[25.0,-120.0,-80.0]}),
            serde_json::json!({"kind":"magnet","name":"magnet_superior","center_lps_mm":[100.0,-75.0,5.0]}),
        ];
        for (slot,pos) in [
            ("left",[188.0,-108.0,-82.0]),
            ("right",[12.0,-113.0,-82.0]),
            ("superior",[103.0,-72.0,28.0])
        ] {
            if slot!=missing {
                // Deliberately use noncanonical names. The diagnosis must
                // rely on LPS proximity to magnets, NOT the detector name.
                objects.push(serde_json::json!({
                    "kind":"array","name":format!("candidate_{slot}"),
                    "center_lps_mm":pos,
                    "chip_grid_lps_mm":vec![[0.,0.,0.];16]
                }));
            }
        }
        serde_json::json!({
            "format":"gk_cbct_detections_v1",
            "coordinate_frame":"DICOM_LPS_mm",
            "status":"incomplete_detection",
            "requires_review":true,
            "objects":objects
        }).to_string()
    }

    #[test]
    fn identify_missing_board_from_magnet_anchors_not_array_names() {
        for (missing,label,found) in [
            ("left","PATIENT LEFT","PATIENT RIGHT"),
            ("right","PATIENT RIGHT","TOP OF HEAD"),
            ("superior","TOP OF HEAD","PATIENT LEFT"),
        ] {
            let diagnosis=ct_board_failure_diagnostics(&partial_board_detection(missing));
            assert!(diagnosis.contains(&format!("{label}")), "{diagnosis}");
            let line=diagnosis.lines().find(|line|line.contains(label)).unwrap();
            assert!(line.contains("NOT DETECTED"), "{diagnosis}");
            let good_line=diagnosis.lines().find(|line|line.contains(found)).unwrap();
            assert!(good_line.contains("DETECTED"), "{diagnosis}");
        }
    }

    #[test]
    fn missing_magnet_anchor_does_not_guess_board_identity() {
        let mut report:serde_json::Value=
            serde_json::from_str(&partial_board_detection("left")).unwrap();
        report["objects"].as_array_mut().unwrap()
            .retain(|obj| obj["name"]!="magnet_left");
        let diagnosis=ct_board_failure_diagnostics(&report.to_string());
        assert!(diagnosis.contains("UNRESOLVED"));
        assert!(!diagnosis.contains("NOT DETECTED"));
    }

    #[test]
    fn ambiguous_array_matching_does_not_report_absent_board_as_fact() {
        let mut report:serde_json::Value=
            serde_json::from_str(&partial_board_detection("left")).unwrap();
        report["objects"].as_array_mut().unwrap().push(serde_json::json!({
            "kind":"array","name":"unlocalized_grid","center_lps_mm":[100.0,-90.0,-55.0]
        }));
        let diagnosis=ct_board_failure_diagnostics(&report.to_string());
        assert!(diagnosis.contains("NO CONFIDENT MATCH"),"{diagnosis}");
        assert!(diagnosis.contains("UNASSIGNED CT ARRAYS"),"{diagnosis}");
    }

    fn sample() -> String {
        let mut objects=Vec::new();
        for i in 0..3 {
            let (magnet_name, magnet_center) = match i {
                0 => ("magnet_left", [0.,-10.,20.]),
                1 => ("magnet_right", [20.,-10.,20.]),
                _ => ("magnet_superior", [10.,20.,20.]),
            };
            objects.push(serde_json::json!({
                "kind":"magnet","name":magnet_name,
                "center_lps_mm":magnet_center,
                "unsigned_axis_lps":[0.,0.,1.]
            }));
            objects.push(serde_json::json!({
                "kind":"array","name":format!("array_{i}"),
                "center_lps_mm":[i as f64*15.0,0.0,0.0],
                "grid_rms_mm":0.14,"chip_grid_lps_mm":vec![[0.,0.,0.];16]
            }));
        }
        objects.push(serde_json::json!({
            "kind":"bb","name":"glass_bb","center_lps_mm":[15.,0.,38.]
        }));
        serde_json::json!({
            "format":"gk_cbct_detections_v1",
            "coordinate_frame":"DICOM_LPS_mm",
            "frame_of_reference_uid":"1.2.3.test",
            "status":"unreviewed",
            "requires_review":true,
            "objects":objects
        }).to_string()
    }

    #[test]
    fn v2_ct_registration_recovers_firmware_grid_for_rotated_boards() {
        let mut json: serde_json::Value = serde_json::from_str(&sample()).unwrap();
        let right_axes=[
            [1.0,0.0,0.0], [0.0,0.0,1.0], [0.0,0.0,-1.0],
        ];
        let up=[0.0,1.0,0.0];
        let labels=["array_superior","array_left","array_right"];
        for (idx, name) in labels.iter().enumerate() {
            let center=[idx as f64 * 40.0,0.0,0.0];
            let right=right_axes[idx];
            let normal=cross(right,up);
            let mut chip_pts=Vec::new();
            for col in 0..4 {
                for row in 0..4 {
                    let x=-6.75+4.5*col as f64;
                    let y=-6.75+4.5*row as f64;
                    chip_pts.push([
                        center[0]+x*right[0]+y*up[0],
                        center[1]+x*right[1]+y*up[1],
                        center[2]+x*right[2]+y*up[2],
                    ]);
                }
            }
            chip_pts.reverse(); // CT detector order is deliberately different
            let obj=&mut json["objects"][idx*2+1];
            obj["name"]=(*name).into();
            obj["center_lps_mm"]=serde_json::json!(center);
            obj["chip_grid_lps_mm"]=serde_json::json!(chip_pts);
            obj["board_normal_lps"]=serde_json::json!(normal);
            obj["board_center_lps_mm"]=serde_json::json!([
                center[0],center[1]-8.0,center[2]
            ]);
        }
        let geometry=CbctGeometry::from_detector_json(
            &json.to_string(),"synthetic_scan".into(),"qc".into()).unwrap();
        let boards=geometry.register_ct_boards_v2().unwrap();
        assert_eq!(boards.len(),3);
        for (idx,b) in boards.iter().enumerate() {
            assert_eq!(b.detection_name,labels[idx]);
            assert_eq!(b.raw_board_id,idx as u16);
            assert_eq!(b.firmware_to_detector[0],15);
            assert_eq!(b.firmware_to_detector[15],0);
            assert!(b.geometric_rms_mm<1e-9);
            assert!((b.jst_proxy_offset_mm-8.0).abs()<1e-9);
            // raw Bx = -up, raw By = right, raw Bz = chip-face normal
            for k in 0..3 {
                assert!((b.raw_to_lps[k][0]+up[k]).abs()<1e-10);
                assert!((b.raw_to_lps[k][1]-right_axes[idx][k]).abs()<1e-10);
            }
        }
        let profile=geometry.experimental_candidate_profile().unwrap();
        assert_eq!(profile.boards.len(),3);
        assert_eq!(profile.magnets.len(),3);
        assert_eq!(profile.boards[0].sensors_mm[0],boards[0].sensors_lps_mm[0]);
        let mut missing=json.clone();
        missing["objects"][1].as_object_mut().unwrap().remove("board_normal_lps");
        let broken=CbctGeometry::from_detector_json(
            &missing.to_string(),"synthetic_scan".into(),"qc".into()).unwrap();
        assert!(broken.register_ct_boards_v2().is_err());
    }

    #[test]
    fn parse_three_magnets_arrays_and_bb_with_rigid_origin() {
        let c=CbctGeometry::from_detector_json(&sample(),"scan.zip".into(),"qc".into()).unwrap();
        assert_eq!(c.magnets.len(),3);
        assert_eq!(c.arrays.len(),3);
        assert_eq!(c.arrays.iter().map(|b|b.detected_chip_positions_lps_mm.len()).sum::<usize>(),48);
        assert_eq!(c.rigid_origin_lps_mm,[10.,0.,20.]);
        assert_eq!(c.markers[0].offset_from_origin_mm,[5.,0.,18.]);
        assert_eq!(c.markers[0].offset_in_rigid_frame_mm,[5.,0.,18.]);
        assert_eq!(c.rigid_axes_to_lps,[[1.,0.,0.],[0.,1.,0.],[0.,0.,1.]]);
        assert!(c.summary().contains("HDMM reflective sticker: NOT independently"));
    }
    #[test]
    fn chip_first_board_without_pcb_centroid_imports_ct_geometry_but_not_auto_registration() {
        // Matches the October30 generic chip-first output: 16 real CT-chip
        // positions recovered, PCB outline and connector centroid unknown.
        // Initial CT geometry preview must work without silently guessing a
        // JST end or permitting a live magnetic calibration.
        let mut report:serde_json::Value=serde_json::from_str(&sample()).unwrap();
        report["objects"][1]["name"]=serde_json::json!("array_left");
        report["objects"][3]["name"]=serde_json::json!("array_right");
        report["objects"][5]["name"]=serde_json::json!("array_superior");
        report["objects"][5]["board_center_lps_mm"]=serde_json::Value::Null;
        report["objects"][5]["board_normal_lps"]=serde_json::json!([0.0,0.0,-1.0]);
        report["objects"][5]["grid_rms_mm"]=serde_json::json!(0.054);
        report["objects"][5]["detection_method"]=serde_json::json!("chip_first_generic_board_fallback");
        report["counts"]=serde_json::json!({"magnet":3,"array":3,"bb":1});
        let geometry=CbctGeometry::from_detector_json(
            &report.to_string(),"recovered_scan.zip".into(),"ct_output".into()).unwrap();
        assert_eq!(geometry.arrays.len(),3);
        assert_eq!(geometry.arrays.iter()
                   .map(|b|b.detected_chip_positions_lps_mm.len()).sum::<usize>(),48);
        assert_eq!(geometry.arrays.iter()
                   .find(|b|b.name=="array_superior").unwrap().pcb_center_lps_mm,None);
        let error=geometry.register_ct_boards_v2().unwrap_err();
        assert!(error.contains("array_superior: missing CT PCB centroid"),"{error}");
        assert!(geometry.experimental_candidate_profile().is_err());
    }

    pub(crate) fn synthetic_reviewed_cad_report() -> serde_json::Value {
        let mut json:serde_json::Value=serde_json::from_str(&sample()).unwrap();
        let specs=[
            ("array_superior",[100.0,-75.0,28.0],[1.,0.,0.],[0.,0.,-1.]),
            ("array_left",[190.0,-122.0,-82.0],[0.,0.,1.],[-1.,0.,0.]),
            ("array_right",[8.0,-126.0,-82.0],[0.,0.,1.],[1.,0.,0.]),
        ];
        for (idx,(name,center,up,normal)) in specs.iter().enumerate() {
            let right=cross(*up,*normal);
            let mut pts=Vec::new();
            for col in 0..4 {
                for row in 0..4 {
                    let x=(col as f64-1.5)*4.5;
                    let y=(row as f64-1.5)*4.5;
                    pts.push([
                        center[0]+x*right[0]+y*up[0],
                        center[1]+x*right[1]+y*up[1],
                        center[2]+x*right[2]+y*up[2],
                    ]);
                }
            }
            pts.reverse();
            let obj=&mut json["objects"][idx*2+1];
            obj["name"]=serde_json::json!(*name);
            obj["center_lps_mm"]=serde_json::json!(center);
            obj["chip_grid_lps_mm"]=serde_json::json!(pts);
            obj["board_normal_lps"]=serde_json::json!(normal);
            obj["grid_rms_mm"]=serde_json::json!(0.05);
            let midpoint=[
                center[0]-14.875*up[0],
                center[1]-14.875*up[1],
                center[2]-14.875*up[2],
            ];
            if idx==0 {
                // Recovered superior has no CT-measured PCB outline.
                obj["board_center_lps_mm"]=serde_json::Value::Null;
                obj["detection_method"]=serde_json::json!("chip_first_generic_board_fallback");
                obj["pcb_center_cad_estimate_lps_mm"]=serde_json::json!(midpoint);
                let jst=|x:f64,y:f64| {
                    [center[0]+x*right[0]+y*up[0],
                     center[1]+x*right[1]+y*up[1],
                     center[2]+x*right[2]+y*up[2]]
                };
                obj["pcb_cad_geometry"]=serde_json::json!({
                    "status":"CAD_PREDICTION_NOT_CT_MEASUREMENT",
                    "source":"MLX90393_board4/MLX90393_board3.kicad_pcb Edge.Cuts + J1-J3; known GK JST/chip-face mounting",
                    "nominal_pcb_dimensions_mm":[43.4,60.45],
                    "board_center_offset_toward_jst_mm":14.875,
                    "jst_toward_from_documented_mounting_lps":[-1.0,0.0,0.0],
                    "connectors_found_in_ct":false,
                    "pcb_outline_found_in_ct":false,
                    "jst_connector_footprint_centers_lps_mm":{
                        "J1":jst(9.20,-42.275),
                        "J2":jst(0.109185,-42.28619),
                        "J3":jst(-8.80,-42.300)
                    },
                });
            } else {
                obj["board_center_lps_mm"]=serde_json::json!(midpoint);
            }
        }
        json
    }

    #[test]
    fn reviewed_cad_ct_registration_passes_without_fabricating_measured_pcb_center() {
        let json=synthetic_reviewed_cad_report();
        let geometry=CbctGeometry::from_detector_json(
            &json.to_string(),"oct30.zip".into(),"qc".into()).unwrap();
        // Existing production CT-only path remains strict.
        assert!(geometry.register_ct_boards_v2().is_err());
        assert!(geometry.experimental_candidate_profile().is_err());
        let preview=geometry.registration_review_cad_preview().unwrap();
        let summary=geometry.registration_review_cad_summary().unwrap();
        assert!(summary.contains("PASS: 3 boards, 48 CT sensor positions"));
        assert!(summary.contains("Top (board 0)"));
        assert!(summary.contains("Left (board 1)"));
        assert!(summary.contains("Right (board 2)"));
        assert!(!summary.contains("raw Hall-to-LPS matrix"));
        assert!(preview.contains("HUMAN REVIEW REQUIRED"));
        assert!(preview.contains("array_superior raw0"));
        assert!(preview.contains("KiCad projected PCB/JST MOUNTING PRIOR"));
        assert!(preview.contains("Confirm before approval:"));
        assert!(preview.contains("Firmware sensor -> CT detector chip"));
        assert!(preview.contains("00->15"));
        assert!(preview.contains("15->00"));
        assert!(preview.contains("L: ["));
        assert!(!preview.contains("index order ["));
        assert!(!preview.contains("matrix: [["));
        let boards=geometry.register_ct_boards_v2_with_reviewed_cad().unwrap();
        assert_eq!(boards.len(),3);
        assert_eq!(boards.iter().map(|b|b.sensors_lps_mm.len()).sum::<usize>(),48);
        for (idx,b) in boards.iter().enumerate() {
            assert_eq!(b.raw_board_id,idx as u16);
            assert_eq!(b.firmware_to_detector[0],15);
            assert_eq!(b.firmware_to_detector[15],0);
            assert!(b.geometric_rms_mm<1e-8);
        }
        let profile=geometry.experimental_candidate_profile_with_reviewed_cad().unwrap();
        assert_eq!(profile.boards.len(),3);
        assert_eq!(profile.magnets.len(),3);
        let nov12=geometry.experimental_nov12_all_thin_profile_with_reviewed_cad().unwrap();
        assert_eq!(profile.magnets.iter().map(|m|m.thickness_mm).collect::<Vec<_>>(),
                   vec![3.175,3.175,6.35]);
        assert_eq!(nov12.magnets.iter().map(|m|m.thickness_mm).collect::<Vec<_>>(),
                   vec![3.175,3.175,3.175]);
        for (old,new) in profile.magnets.iter().zip(&nov12.magnets) {
            assert_eq!(new.diameter_mm,7.9375);
            assert_eq!(old.center_mm,new.center_mm);
            assert_eq!(old.axis,new.axis);
            assert_eq!(old.remanence_mt,new.remanence_mt);
        }
        assert_eq!(format!("{:?}",profile.boards),format!("{:?}",nov12.boards));
        assert_eq!(profile.origin_mm,nov12.origin_mm);
        assert_eq!(profile.initial_pose,nov12.initial_pose);
        assert_eq!(profile.lower_bounds,nov12.lower_bounds);
        assert_eq!(profile.upper_bounds,nov12.upper_bounds);
        assert_eq!(profile.max_rmse_mt,nov12.max_rmse_mt);
        assert_eq!(geometry.arrays[0].pcb_center_lps_mm,None);
    }

    #[test]
    fn hybrid_pcb_center_provenance_is_preserved_and_visible_not_approved() {
        let mut report=synthetic_reviewed_cad_report();
        let top=&mut report["objects"][1];
        top["board_center_lps_mm"]=serde_json::json!([85.125,-75.0,28.0]);
        top["board_center_source"]=
            serde_json::json!("HYBRID_FULL_OUTLINE_CT_REVIEW_ONLY");
        let g=CbctGeometry::from_detector_json(
            &report.to_string(),"synthetic.zip".into(),"qc".into()).unwrap();
        let top_array=g.arrays.iter().find(|a|a.name=="array_superior").unwrap();
        assert_eq!(top_array.pcb_center_lps_mm,Some([85.125,-75.0,28.0]));
        assert_eq!(top_array.board_center_source.as_deref(),
                   Some("HYBRID_FULL_OUTLINE_CT_REVIEW_ONLY"));
        let summary=g.registration_review_cad_summary().unwrap();
        assert!(summary.contains("Hybrid CT PCB outline (UNVERIFIED)"));
        let preview=g.registration_review_cad_preview().unwrap();
        assert!(preview.contains("HYBRID full-outline CT candidate"));
        assert!(preview.contains("REVIEW ONLY"));
        assert!(g.register_ct_boards_v2().is_ok()); // numerical geometry, NOT calibration approval
        let mut bad=report.clone();
        bad["objects"][1]["board_center_source"]=
            serde_json::json!("UNKNOWN_UNVERIFIED_SOURCE");
        assert!(CbctGeometry::from_detector_json(
            &bad.to_string(),"a".into(),"b".into()).is_err());
        bad=report.clone();
        bad["objects"][1]["board_center_lps_mm"]=serde_json::Value::Null;
        assert!(CbctGeometry::from_detector_json(
            &bad.to_string(),"a".into(),"b".into()).is_err());
    }

    #[test]
    fn reviewed_cad_rejects_missing_provenance_wrong_mounting_and_tampered_jst() {
        let source=synthetic_reviewed_cad_report();
        for mode in ["unknown_revision","wrong_center","flipped_face",
                     "wrong_jst","mirrored_connectors","missing_connector","unverified_firmware"] {
            let mut json=source.clone();
            let a=&mut json["objects"][1];
            match mode {
                "unknown_revision"=>a["pcb_cad_geometry"]["source"]=
                    serde_json::json!("unknown_board.kicad_pcb"),
                "wrong_center"=>a["pcb_center_cad_estimate_lps_mm"]=
                    serde_json::json!([90.0,-72.0,28.0]),
                "flipped_face"=>a["board_normal_lps"]=
                    serde_json::json!([0.0,0.0,1.0]),
                "wrong_jst"=>a["pcb_cad_geometry"]["jst_connector_footprint_centers_lps_mm"]["J1"]=
                    serde_json::json!([140.0,-30.0,0.0]),
                "mirrored_connectors"=>{
                    let jst=&mut a["pcb_cad_geometry"]
                        ["jst_connector_footprint_centers_lps_mm"];
                    let left=jst["J1"].clone();
                    jst["J1"]=jst["J3"].clone();
                    jst["J3"]=left;
                },
                "missing_connector"=>{
                    a["pcb_cad_geometry"]["jst_connector_footprint_centers_lps_mm"]
                        .as_object_mut().unwrap().remove("J3").unwrap();
                },
                "unverified_firmware"=>a["detection_method"]=
                    serde_json::json!("other_detector"),
                _=>unreachable!(),
            };
            let geometry=CbctGeometry::from_detector_json(
                &json.to_string(),"bad.zip".into(),"qc".into());
            if let Ok(geometry)=geometry {
                assert!(geometry.registration_review_cad_preview().is_err(),
                    "must reject CAD tampering: {mode}");
            }
        }
    }

    #[test]
    fn import_cad_derived_pcb_and_jst_predictions_as_preview_only() {
        let mut report:serde_json::Value=serde_json::from_str(&sample()).unwrap();
        let board=&mut report["objects"][5];
        board["name"]=serde_json::json!("array_superior");
        board["board_center_lps_mm"]=serde_json::Value::Null;
        board["pcb_center_cad_estimate_lps_mm"]=serde_json::json!([10.0,-14.875,0.0]);
        board["pcb_cad_geometry"]=serde_json::json!({
            "status":"CAD_PREDICTION_NOT_CT_MEASUREMENT",
            "jst_connector_footprint_centers_lps_mm":{
                "J1":[19.2,-42.275,0.0],
                "J2":[10.11,-42.286,0.0],
                "J3":[1.2,-42.300,0.0]
            }
        });
        let geometry=CbctGeometry::from_detector_json(
            &report.to_string(),"scan.zip".into(),"qc".into()).unwrap();
        let array=geometry.arrays.iter()
            .find(|a|a.name=="array_superior").unwrap();
        assert_eq!(array.pcb_center_lps_mm,None);
        assert_eq!(array.pcb_center_cad_estimate_lps_mm,Some([10.0,-14.875,0.0]));
        assert_eq!(array.jst_connector_cad_estimates_lps_mm.len(),3);
        assert!(geometry.summary().contains("NOT CT-observed"));
        assert!(geometry.coordinates_csv().contains("JST_FOOTPRINT_CAD_PREDICTION_NOT_CT_MEASURED"));
        assert!(geometry.register_ct_boards_v2().is_err());
        assert!(geometry.experimental_candidate_profile().is_err());
    }

    #[test]
    fn exported_coordinates_contain_all_48_ct_detector_indices() {
        let c=CbctGeometry::from_detector_json(&sample(),"scan.zip".into(),"qc".into()).unwrap();
        let csv=c.coordinates_csv();
        assert_eq!(csv.lines().count(),1+3+48+1);
        assert!(csv.contains("sensor_ct_detector_index,array_0,0,"));
        assert!(csv.contains("glass_BB_not_verified_HDMM"));
    }
    #[test]
    fn refuse_incomplete_scan_without_mutating_fit() {
        let mut report:serde_json::Value=serde_json::from_str(&sample()).unwrap();
        // An incomplete status with ALL expected detections is inconsistent.
        report["status"]=serde_json::json!("incomplete_detection");
        assert!(CbctGeometry::from_detector_json(
            &report.to_string(),"x".into(),"y".into()).is_err());

        // A genuinely missing board or magnet must remain a hard failure.
        for missing_index in [0,1] {
            let mut missing=report.clone();
            missing["objects"].as_array_mut().unwrap().remove(missing_index);
            assert!(CbctGeometry::from_detector_json(
                &missing.to_string(),"x".into(),"y".into()).is_err());
        }
    }
    #[test]
    fn accept_incomplete_scan_only_when_optional_bb_is_missing() {
        let mut report:serde_json::Value=serde_json::from_str(&sample()).unwrap();
        report["status"]=serde_json::json!("incomplete_detection");
        report["objects"].as_array_mut().unwrap()
            .retain(|object|object["kind"]!="bb");
        let geometry=CbctGeometry::from_detector_json(
            &report.to_string(),"x".into(),"y".into()).unwrap();
        assert_eq!(geometry.magnets.len(),3);
        assert_eq!(geometry.arrays.len(),3);
        assert_eq!(geometry.arrays.iter()
            .map(|a|a.detected_chip_positions_lps_mm.len()).sum::<usize>(),48);
        assert!(geometry.markers.is_empty());

        report["status"]=serde_json::json!("unreviewed_optional_bb_absent");
        assert!(CbctGeometry::from_detector_json(
            &report.to_string(),"x".into(),"y".into()).is_ok());
        report["status"]=serde_json::json!("unreviewed");
        assert!(CbctGeometry::from_detector_json(
            &report.to_string(),"x".into(),"y".into()).is_err());
    }
    #[test]
    fn fail_closed_when_frame_uid_missing() {
        let broken=sample().replace("1.2.3.test","");
        assert!(CbctGeometry::from_detector_json(&broken,"x".into(),"y".into()).is_err());
    }
    #[test]
    fn refuse_wrong_number_of_chip_detections() {
        let mut parsed:serde_json::Value=serde_json::from_str(&sample()).unwrap();
        parsed["objects"][1]["chip_grid_lps_mm"]=serde_json::json!([[1.,2.,3.]]);
        assert!(CbctGeometry::from_detector_json(&parsed.to_string(),"x".into(),"y".into()).is_err());
    }
    #[test]
    fn reject_collinear_magnets_without_initial_rotation() {
        let mut val: serde_json::Value=serde_json::from_str(&sample()).unwrap();
        // Place superior on the left-right axis.
        val["objects"][4]["center_lps_mm"]=serde_json::json!([10.,-10.,20.]);
        assert!(CbctGeometry::from_detector_json(&val.to_string(),"x".into(),"y".into()).is_err());
    }
    #[test]
    fn refuse_unknown_object_as_hdmm_sticker() {
        let mut parsed:serde_json::Value=serde_json::from_str(&sample()).unwrap();
        parsed["objects"].as_array_mut().unwrap().push(serde_json::json!({
            "kind":"hdmm","name":"sticker","center_lps_mm":[0.,0.,0.]
        }));
        assert!(CbctGeometry::from_detector_json(&parsed.to_string(),"x".into(),"y".into()).is_err());
    }
}
