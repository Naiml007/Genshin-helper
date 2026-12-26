//! DoG Scale-Space SIFT (`SiftExtractor` implementing `FeatureMatcher`),
//! RootSIFT (`L1 + sqrt`) and quantized `u8` helpers.

use crate::ops::color::frame_view_to_gray_array;
use crate::ops::filters::{RowSpans, gaussian_blur_spanned, span_union};
use crate::ops::resize::resize_f32_2x_linear_spanned;
use crate::ops::{CvError, CvResult, FeatureMatcher, KeyPoint};
use gh_core::frame::FrameView;
use ndarray::{Array2, ArrayView2};
use rayon::prelude::*;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SiftParams {
    pub nfeatures: usize,
    pub n_octave_layers: usize,
    pub contrast_threshold: f64,
    pub edge_threshold: f64,
    pub sigma: f64,
}

impl Default for SiftParams {
    fn default() -> Self {
        Self {
            nfeatures: 0,
            n_octave_layers: 3,
            contrast_threshold: 0.04,
            edge_threshold: 10.0,
            sigma: 1.6,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SiftExtractor {
    pub params: SiftParams,
}

impl SiftExtractor {
    pub fn new(
        nfeatures: usize,
        contrast_threshold: f64,
        edge_threshold: f64,
    ) -> Self {
        Self {
            params: SiftParams {
                nfeatures,
                n_octave_layers: 3,
                contrast_threshold,
                edge_threshold,
                sigma: 1.6,
            },
        }
    }

    pub fn detect_and_compute(
        &self,
        gray: ArrayView2<'_, u8>,
        mask: Option<ArrayView2<'_, u8>>,
    ) -> CvResult<(Vec<KeyPoint>, Vec<[f32; 128]>)> {
        let (h, w) = gray.dim();
        if h < 4 || w < 4 {
            return Ok((Vec::new(), Vec::new()));
        }
        if let Some(m) = mask
            && m.dim() != (h, w)
        {
            return Err(CvError::ShapeMismatch("SIFT mask dimension mismatch".into()));
        }

        // Convert to [0, 1] float32 and build -1 octave base image (2x upscaled, sigma=1.6)
        let mut base_0 = Array2::<f32>::zeros((h, w));
        let base_s = base_0.as_slice_mut().expect("contiguous");
        if let Some(gs) = gray.as_slice() {
            for (dst, &raw) in base_s.iter_mut().zip(gs.iter()) {
                *dst = raw as f32 * (1.0 / 255.0);
            }
        } else {
            for (dst, &raw) in base_s.iter_mut().zip(gray.iter()) {
                *dst = raw as f32 * (1.0 / 255.0);
            }
        }
        // Cave floor images are mostly transparent, which is zero here and stays zero in every layer
        // except near the content, so each layer remembers where its content is.
        let spans: RowSpans = base_s
            .chunks_exact(w)
            .map(|row| {
                let lo = row.iter().position(|&v| v != 0.0);
                let hi = row.iter().rposition(|&v| v != 0.0);
                lo.zip(hi).map_or((0, 0), |(lo, hi)| (lo, hi + 1))
            })
            .collect();
        let up2 = resize_f32_2x_linear_spanned(base_0.view(), &spans);
        let blur = |(img, spans): &(Array2<f32>, RowSpans), sigma: f64| {
            let ks = ((sigma * 6.0).ceil() as usize | 1).max(3);
            gaussian_blur_spanned(img.view(), spans, ks, ks, sigma, sigma)
        };
        let sig_diff = (self.params.sigma * self.params.sigma - 1.0).max(0.01).sqrt();
        let init_img = blur(&up2, sig_diff)?;
        drop(up2);

        let min_dim = (w * 2).min(h * 2);
        let max_octaves = ((min_dim as f64).log2().floor() as isize - 2).clamp(1, 7) as usize;
        let n_oct_layers = self.params.n_octave_layers.max(1);
        let n_gauss_layers = n_oct_layers + 3;

        // Incremental blur sigmas matching Lowe / OpenCV
        let k = 2.0f64.powf(1.0 / n_oct_layers as f64);
        let mut sigmas = vec![0.0f64; n_gauss_layers];
        sigmas[0] = self.params.sigma;
        for (i, slot) in sigmas.iter_mut().enumerate().skip(1) {
            let sig_prev = self.params.sigma * k.powi((i - 1) as i32);
            let sig_total = sig_prev * k;
            *slot = (sig_total * sig_total - sig_prev * sig_prev).max(1e-6).sqrt();
        }

        let mut init_opt = Some(init_img);
        let mut gauss_pyr: Vec<Vec<(Array2<f32>, RowSpans)>> = Vec::with_capacity(max_octaves);
        for o in 0..max_octaves {
            let mut oct = Vec::with_capacity(n_gauss_layers);
            if o == 0 {
                oct.push(init_opt.take().unwrap());
            } else {
                let (prev, prev_spans) = &gauss_pyr[o - 1][n_oct_layers];
                let (ph, pw) = prev.dim();
                let nh = ph / 2;
                let nw = pw / 2;
                if nh < 8 || nw < 8 {
                    break;
                }
                let prev_s = prev.as_slice().expect("contiguous gauss layer");
                let mut down = Array2::<f32>::zeros((nh, nw));
                let down_s = down.as_slice_mut().expect("contiguous down");
                let mut spans = RowSpans::with_capacity(nh);
                for y in 0..nh {
                    let (lo, hi) = prev_spans[y * 2];
                    let (lo, hi) = (lo.div_ceil(2), hi.div_ceil(2).min(nw));
                    let prow = &prev_s[(y * 2) * pw..(y * 2) * pw + pw];
                    let drow = &mut down_s[y * nw..(y + 1) * nw];
                    for x in lo..hi {
                        drow[x] = prow[x * 2];
                    }
                    spans.push((lo, hi));
                }
                oct.push((down, spans));
            }
            for &sig in sigmas.iter().skip(1) {
                let blurred = blur(oct.last().unwrap(), sig)?;
                oct.push(blurred);
            }
            gauss_pyr.push(oct);
        }

        let prelim_thresh = (0.5 * self.params.contrast_threshold / n_oct_layers as f64) as f32;
        let edge_r = self.params.edge_threshold;
        let edge_thresh_ratio = ((edge_r + 1.0) * (edge_r + 1.0)) / edge_r;
        const BORDER: usize = 5;
        const SIFT_MAX_INTERP_STEPS: usize = 5;

        #[derive(Clone, Copy)]
        struct RawCandidate {
            o: usize,
            ul: usize,
            x: usize,
            y: usize,
            off_x: f64,
            off_y: f64,
            fx_img: f32,
            fy_img: f32,
            scale_in_oct: f64,
            kpt_size: f32,
            response: f32,
        }

        /// Rows searched per task.
        const ROWS_PER_TASK: usize = 48;
        let mut candidates: Vec<RawCandidate> = Vec::new();
        for (o, oct) in gauss_pyr.iter().enumerate() {
            let oct_scale = 0.5f64 * (1usize << o) as f64;
            let (oh, ow) = oct[0].0.dim();
            if oh <= BORDER * 2 || ow <= BORDER * 2 {
                continue;
            }
            let layers: Vec<&[f32]> = oct
                .iter()
                .map(|(img, _)| img.as_slice().expect("contiguous gauss layer"))
                .collect();
            // Difference of Gaussians, worked out where it is read: storing it would take almost as
            // much memory as the layers themselves.
            let dog: Vec<Dog<'_>> = layers.windows(2).map(|p| Dog { lower: p[0], upper: p[1] }).collect();

            let content = &oct[n_oct_layers + 2].1;
            // Candidates of the rows `ys`, one list per layer.
            let search_rows = |ys: std::ops::Range<usize>| -> Vec<Vec<RawCandidate>> {
                let mut found: Vec<Vec<RawCandidate>> = vec![Vec::new(); n_oct_layers];
                let (lo, hi) = content[ys.start - 1..=ys.end].iter().fold((0, 0), |a, &b| span_union(a, b));
                let cols = lo.saturating_sub(1).max(BORDER - 1)..(hi + 1).min(ow - BORDER + 1);
                if lo >= hi || cols.len() < 3 {
                    return found;
                }
                let mut extrema = ExtremaRows::new(&dog, ow, cols.clone(), ys.start - 1);
                for y_init in ys {
                    extrema.advance(y_init + 1);
                    for layer_init in 1..=n_oct_layers {
                        let candidates = &mut found[layer_init - 1];
                        for x_init in extrema.find(layer_init, y_init, prelim_thresh) {
                            // Subpixel 3D Taylor refinement
                            let mut x = x_init as isize;
                            let mut y = y_init as isize;
                            let mut layer = layer_init as isize;
                            let mut converged = false;
                            let mut offset = [0.0f64; 3];
                            for _ in 0..SIFT_MAX_INTERP_STEPS {
                                if x < BORDER as isize
                                    || x >= (ow - BORDER) as isize
                                    || y < BORDER as isize
                                    || y >= (oh - BORDER) as isize
                                    || layer < 1
                                    || layer > n_oct_layers as isize
                                {
                                    break;
                                }
                                let ux = x as usize;
                                let uy = y as usize;
                                let ul = layer as usize;
                                let dp = dog[ul - 1];
                                let dc = dog[ul];
                                let dn = dog[ul + 1];
                                let c_row = uy * ow + ux;
                                let u_row = (uy - 1) * ow + ux;
                                let d_row = (uy + 1) * ow + ux;

                                let dx = 0.5 * (dc.at(c_row + 1) - dc.at(c_row - 1)) as f64;
                                let dy = 0.5 * (dc.at(d_row) - dc.at(u_row)) as f64;
                                let ds = 0.5 * (dn.at(c_row) - dp.at(c_row)) as f64;
                                let v2 = 2.0 * dc.at(c_row) as f64;
                                let dxx = dc.at(c_row + 1) as f64 + dc.at(c_row - 1) as f64 - v2;
                                let dyy = dc.at(d_row) as f64 + dc.at(u_row) as f64 - v2;
                                let dss = dn.at(c_row) as f64 + dp.at(c_row) as f64 - v2;
                                let dxy = 0.25
                                    * (dc.at(d_row + 1) as f64
                                        - dc.at(d_row - 1) as f64
                                        - dc.at(u_row + 1) as f64
                                        + dc.at(u_row - 1) as f64);
                                let dxs = 0.25
                                    * (dn.at(c_row + 1) as f64
                                        - dn.at(c_row - 1) as f64
                                        - dp.at(c_row + 1) as f64
                                        + dp.at(c_row - 1) as f64);
                                let dys = 0.25
                                    * (dn.at(d_row) as f64
                                        - dn.at(u_row) as f64
                                        - dp.at(d_row) as f64
                                        + dp.at(u_row) as f64);

                                let h_mat = [
                                    [dxx, dxy, dxs],
                                    [dxy, dyy, dys],
                                    [dxs, dys, dss],
                                ];
                                let rhs = [-dx, -dy, -ds];
                                let Some(sol) = solve_3x3(&h_mat, &rhs) else {
                                    break;
                                };
                                offset = sol;
                                if offset[0].abs() < 0.5
                                    && offset[1].abs() < 0.5
                                    && offset[2].abs() < 0.5
                                {
                                    converged = true;
                                    break;
                                }
                                if !offset[0].is_finite()
                                    || !offset[1].is_finite()
                                    || !offset[2].is_finite()
                                    || offset[0].abs() > 1e4
                                    || offset[1].abs() > 1e4
                                    || offset[2].abs() > 1e4
                                {
                                    break;
                                }
                                x += offset[0].round() as isize;
                                y += offset[1].round() as isize;
                                layer += offset[2].round() as isize;
                            }
                            if !converged {
                                continue;
                            }
                            if x < BORDER as isize
                                || x >= (ow - BORDER) as isize
                                || y < BORDER as isize
                                || y >= (oh - BORDER) as isize
                                || layer < 1
                                || layer > n_oct_layers as isize
                            {
                                continue;
                            }
                            let ux = x as usize;
                            let uy = y as usize;
                            let ul = layer as usize;
                            let dp = dog[ul - 1];
                            let dc = dog[ul];
                            let dn = dog[ul + 1];
                            let c_row = uy * ow + ux;
                            let u_row = (uy - 1) * ow + ux;
                            let d_row = (uy + 1) * ow + ux;

                            let dx = 0.5 * (dc.at(c_row + 1) - dc.at(c_row - 1)) as f64;
                            let dy = 0.5 * (dc.at(d_row) - dc.at(u_row)) as f64;
                            let ds = 0.5 * (dn.at(c_row) - dp.at(c_row)) as f64;
                            let contr = dc.at(c_row) as f64
                                + 0.5 * (dx * offset[0] + dy * offset[1] + ds * offset[2]);
                            if contr.abs() * (n_oct_layers as f64) < self.params.contrast_threshold {
                                continue;
                            }

                            // Edge response check
                            let v2 = 2.0 * dc.at(c_row) as f64;
                            let dxx = dc.at(c_row + 1) as f64 + dc.at(c_row - 1) as f64 - v2;
                            let dyy = dc.at(d_row) as f64 + dc.at(u_row) as f64 - v2;
                            let dxy = 0.25
                                * (dc.at(d_row + 1) as f64
                                    - dc.at(d_row - 1) as f64
                                    - dc.at(u_row + 1) as f64
                                    + dc.at(u_row - 1) as f64);
                            let tr = dxx + dyy;
                            let det = dxx * dyy - dxy * dxy;
                            if det <= 0.0 || tr * tr >= edge_thresh_ratio * det {
                                continue;
                            }

                            let fx_img = (x as f64 + offset[0]) * oct_scale;
                            let fy_img = (y as f64 + offset[1]) * oct_scale;
                            if let Some(m) = mask {
                                let mx = (fx_img.round() as isize).clamp(0, w as isize - 1) as usize;
                                let my = (fy_img.round() as isize).clamp(0, h as isize - 1) as usize;
                                if m[[my, mx]] == 0 {
                                    continue;
                                }
                            }

                            let scale_in_oct = self.params.sigma
                                * 2.0f64.powf((layer as f64 + offset[2]) / n_oct_layers as f64);
                            candidates.push(RawCandidate {
                                o,
                                ul,
                                x: ux,
                                y: uy,
                                off_x: offset[0],
                                off_y: offset[1],
                                fx_img: fx_img as f32,
                                fy_img: fy_img as f32,
                                scale_in_oct,
                                kpt_size: (scale_in_oct * oct_scale * 2.0) as f32,
                                response: contr.abs() as f32,
                            });
                        }
                    }
                }
                found
            };
            let end = oh - BORDER;
            let tasks = (end - BORDER).div_ceil(ROWS_PER_TASK);
            let task_rows = |t: usize| {
                let first = BORDER + t * ROWS_PER_TASK;
                first..(first + ROWS_PER_TASK).min(end)
            };
            let mut found: Vec<Vec<Vec<RawCandidate>>> = if tasks == 1 {
                vec![search_rows(task_rows(0))]
            } else {
                (0..tasks).into_par_iter().map(|t| search_rows(task_rows(t))).collect()
            };
            // Layer by layer, top to bottom.
            for layer in 0..n_oct_layers {
                for task in &mut found {
                    candidates.append(&mut task[layer]);
                }
            }
        }

        // Prune weak DoG candidates BEFORE computing expensive orientation histograms & 128-D descriptors.
        // Keep +32 cushion so any candidate yielding 0 orientations cannot shortchange nfeatures.
        if self.params.nfeatures > 0 && candidates.len() > self.params.nfeatures + 32 {
            candidates.sort_by(|a, b| {
                b.response
                    .total_cmp(&a.response)
                    .then_with(|| (a.o, a.ul, a.y, a.x).cmp(&(b.o, b.ul, b.y, b.x)))
            });
            candidates.truncate(self.params.nfeatures + 32);
        }

        let grads: Vec<Vec<OnceLock<GradientMap<'_>>>> = gauss_pyr
            .iter()
            .map(|oct| oct.iter().map(|_| OnceLock::new()).collect())
            .collect();
        let process_candidate = |cand: &RawCandidate| -> Vec<(KeyPoint, [f32; 128])> {
            let grad = grads[cand.o][cand.ul]
                .get_or_init(|| GradientMap::new(&gauss_pyr[cand.o][cand.ul].0));

            let hist = calc_orientation_hist(
                grad,
                cand.x,
                cand.y,
                (3.0 * 1.5 * cand.scale_in_oct).round() as isize,
                1.5 * cand.scale_in_oct,
            );
            let max_h = hist.iter().copied().fold(0.0f64, f64::max);
            if max_h <= 0.0 {
                return Vec::new();
            }
            let mag_thr = max_h * 0.8;
            let mut out = Vec::with_capacity(2);
            for b in 0..36 {
                let prev_b = (b + 35) % 36;
                let next_b = (b + 1) % 36;
                if hist[b] > hist[prev_b] && hist[b] > hist[next_b] && hist[b] >= mag_thr {
                    let denom = hist[prev_b] - 2.0 * hist[b] + hist[next_b];
                    let sub = if denom.abs() > 1e-12 {
                        0.5 * (hist[prev_b] - hist[next_b]) / denom
                    } else {
                        0.0
                    };
                    let mut bin = b as f64 + sub;
                    if bin < 0.0 {
                        bin += 36.0;
                    } else if bin >= 36.0 {
                        bin -= 36.0;
                    }
                    let angle_deg = (360.0 - bin * 10.0) % 360.0;
                    let desc = calc_sift_descriptor(
                        grad,
                        cand.x as f64 + cand.off_x,
                        cand.y as f64 + cand.off_y,
                        angle_deg,
                        cand.scale_in_oct,
                    );
                    out.push((
                        KeyPoint {
                            x: cand.fx_img,
                            y: cand.fy_img,
                            size: cand.kpt_size,
                            angle: angle_deg as f32,
                            response: cand.response,
                            octave: cand.o as i32 - 1,
                        },
                        desc,
                    ));
                }
            }
            out
        };

        let mut pairs: Vec<(KeyPoint, [f32; 128])> = if candidates.len() >= 16 {
            candidates
                .par_iter()
                .map(process_candidate)
                .collect::<Vec<_>>()
                .into_iter()
                .flatten()
                .collect()
        } else {
            candidates.iter().flat_map(process_candidate).collect()
        };

        // Retain top nfeatures by response if requested
        if self.params.nfeatures > 0 && pairs.len() > self.params.nfeatures {
            pairs.sort_by(|a, b| b.0.response.total_cmp(&a.0.response));
            pairs.truncate(self.params.nfeatures);
        }

        let mut keypoints = Vec::with_capacity(pairs.len());
        let mut descriptors = Vec::with_capacity(pairs.len());
        for (kp, desc) in pairs {
            keypoints.push(kp);
            descriptors.push(desc);
        }
        Ok((keypoints, descriptors))
    }
}

impl FeatureMatcher for SiftExtractor {
    fn extract_keypoints_and_descriptors(&self, gray: FrameView<'_>) -> Vec<([f32; 2], Vec<f32>)> {
        let Ok(arr) = frame_view_to_gray_array(gray) else {
            return Vec::new();
        };
        let Ok((kps, des)) = self.detect_and_compute(arr.view(), None) else {
            return Vec::new();
        };
        kps.into_iter()
            .zip(des)
            .map(|(k, d)| ([k.x, k.y], d.to_vec()))
            .collect()
    }
}

/// One difference-of-Gaussians layer: `upper - lower`.
#[derive(Clone, Copy)]
struct Dog<'a> {
    lower: &'a [f32],
    upper: &'a [f32],
}

impl Dog<'_> {
    #[inline]
    fn at(self, idx: usize) -> f32 {
        self.upper[idx] - self.lower[idx]
    }
}

/// The three rows of every DoG layer around the row being searched, limited to `cols`, each with
/// the largest and smallest of three horizontal neighbours.
struct ExtremaRows<'a> {
    dog: &'a [Dog<'a>],
    ow: usize,
    cols: std::ops::Range<usize>,
    /// First row not loaded yet.
    next: usize,
    /// `[value, max of 3, min of 3]` rows, see [`Self::at`].
    buf: Vec<f32>,
    is_extremum: Vec<u32>,
}

impl<'a> ExtremaRows<'a> {
    fn new(dog: &'a [Dog<'a>], ow: usize, cols: std::ops::Range<usize>, first_row: usize) -> Self {
        let n = cols.len();
        Self { dog, ow, cols, next: first_row, buf: vec![0.0; dog.len() * 9 * n], is_extremum: vec![0; n] }
    }

    fn at(n: usize, layer: usize, y: usize, kind: usize) -> std::ops::Range<usize> {
        let start = (layer * 9 + (y % 3) * 3 + kind) * n;
        start..start + n
    }

    /// Loads rows up to and including `last`.
    fn advance(&mut self, last: usize) {
        let n = self.cols.len();
        while self.next <= last {
            let src = self.next * self.ow + self.cols.start..self.next * self.ow + self.cols.end;
            for (l, d) in self.dog.iter().enumerate() {
                let rows = &mut self.buf[Self::at(n, l, self.next, 0).start..][..3 * n];
                let (v, rest) = rows.split_at_mut(n);
                let (hi, lo) = rest.split_at_mut(n);
                for ((v, &u), &w) in v.iter_mut().zip(&d.upper[src.clone()]).zip(&d.lower[src.clone()]) {
                    *v = u - w;
                }
                let (a, b, c) = (&v[..n - 2], &v[1..n - 1], &v[2..]);
                let (hi, lo) = (&mut hi[1..n - 1], &mut lo[1..n - 1]);
                for i in 0..n - 2 {
                    hi[i] = max(max(a[i], b[i]), c[i]);
                    lo[i] = min(min(a[i], b[i]), c[i]);
                }
            }
            self.next += 1;
        }
    }

    /// Columns where `layer` is above `thresh` in magnitude and beyond all 26 neighbours at row `y`.
    fn find(&mut self, layer: usize, y: usize, thresh: f32) -> impl Iterator<Item = usize> + '_ {
        let n = self.cols.len();
        let m = n - 2;
        let buf = &self.buf;
        let row = |l: usize, y: usize, kind: usize| &buf[Self::at(n, l, y, kind)][1..][..m];
        let around = |kind: usize| {
            [
                row(layer - 1, y - 1, kind),
                row(layer - 1, y, kind),
                row(layer - 1, y + 1, kind),
                row(layer, y - 1, kind),
                row(layer, y + 1, kind),
                row(layer + 1, y - 1, kind),
                row(layer + 1, y, kind),
                row(layer + 1, y + 1, kind),
            ]
        };
        let ([h0, h1, h2, h3, h4, h5, h6, h7], [l0, l1, l2, l3, l4, l5, l6, l7]) = (around(1), around(2));
        let curr = &buf[Self::at(n, layer, y, 0)];
        let (left, val, right) = (&curr[..m], &curr[1..][..m], &curr[2..][..m]);
        let flags = &mut self.is_extremum[..m];
        for i in 0..m {
            let hi = max(max(max(h0[i], h1[i]), max(h2[i], h3[i])), max(max(h4[i], h5[i]), max(h6[i], h7[i])));
            let lo = min(min(min(l0[i], l1[i]), min(l2[i], l3[i])), min(min(l4[i], l5[i]), min(l6[i], l7[i])));
            let (hi, lo) = (max(hi, max(left[i], right[i])), min(lo, min(left[i], right[i])));
            let v = val[i];
            flags[i] = u32::from((v > hi) & (v > thresh)) | u32::from((v < lo) & (-v > thresh));
        }
        let first = self.cols.start + 1;
        self.is_extremum[..m].iter().enumerate().filter(|(_, f)| **f != 0).map(move |(i, _)| first + i)
    }
}

#[inline]
fn max(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

#[inline]
fn min(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}

fn solve_3x3(a: &[[f64; 3]; 3], b: &[f64; 3]) -> Option<[f64; 3]> {
    let det = a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1])
        - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
        + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0]);
    if det.abs() <= 1e-14 {
        return None;
    }
    let inv = 1.0 / det;
    let x0 = (b[0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1])
        - a[0][1] * (b[1] * a[2][2] - a[1][2] * b[2])
        + a[0][2] * (b[1] * a[2][1] - a[1][1] * b[2]))
        * inv;
    let x1 = (a[0][0] * (b[1] * a[2][2] - a[1][2] * b[2])
        - b[0] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
        + a[0][2] * (a[1][0] * b[2] - b[1] * a[2][0]))
        * inv;
    let x2 = (a[0][0] * (a[1][1] * b[2] - b[1] * a[2][1])
        - a[0][1] * (a[1][0] * b[2] - b[1] * a[2][0])
        + b[0] * (a[1][0] * a[2][1] - a[1][1] * a[2][0]))
        * inv;
    Some([x0, x1, x2])
}

/// Image gradients of one Gaussian layer, computed on first use and shared by every keypoint whose
/// window covers the pixel. Windows overlap heavily, so most `atan2` calls are repeats.
struct GradientMap<'a> {
    img: &'a [f32],
    h: usize,
    w: usize,
    /// `magnitude bits << 32 | angle bits`; `0` = not computed yet (also the value of a flat pixel
    /// with angle `+0`, which is then simply recomputed). Racing writers store the same value.
    /// Empty for layers above [`GRADIENT_MAP_MAX_PX`], which are computed directly.
    cells: Vec<AtomicU64>,
}

/// Largest layer that gets a cache (8 MiB); keeps whole-tile index builds from growing RAM.
const GRADIENT_MAP_MAX_PX: usize = 1 << 20;

impl<'a> GradientMap<'a> {
    fn new(layer: &'a Array2<f32>) -> Self {
        let (h, w) = layer.dim();
        Self {
            img: layer.as_slice().expect("contiguous gauss_img"),
            h,
            w,
            cells: if h * w <= GRADIENT_MAP_MAX_PX {
                std::iter::repeat_with(|| AtomicU64::new(0)).take(h * w).collect()
            } else {
                Vec::new()
            },
        }
    }

    /// `(magnitude, angle in degrees within [-180, 180])` at interior pixel `idx`.
    #[inline]
    fn at(&self, idx: usize) -> (f32, f32) {
        let cell = self.cells.get(idx);
        let packed = cell.map_or(0, |c| c.load(Ordering::Relaxed));
        if packed != 0 {
            return (f32::from_bits((packed >> 32) as u32), f32::from_bits(packed as u32));
        }
        let gx = self.img[idx + 1] - self.img[idx - 1];
        let gy = self.img[idx - self.w] - self.img[idx + self.w];
        let mag = (gx * gx + gy * gy).sqrt();
        let deg = gy.atan2(gx).to_degrees();
        if let Some(c) = cell {
            c.store(
                (u64::from(mag.to_bits()) << 32) | u64::from(deg.to_bits()),
                Ordering::Relaxed,
            );
        }
        (mag, deg)
    }
}

/// `t.rem_euclid(8.0)` without the `fmod` call for the range descriptors use (`|t| < 8`).
#[inline]
fn wrap_ori_bin(t: f32) -> f32 {
    if (0.0..8.0).contains(&t) {
        t
    } else if t > -8.0 && t < 0.0 {
        t + 8.0
    } else {
        t.rem_euclid(8.0)
    }
}

/// `v.floor()` for `v > -1`, without a libm call on baseline x86-64 (no SSE4.1 `roundsd`).
#[inline]
fn floor_above_minus_one(v: f64) -> isize {
    if v < 0.0 { -1 } else { v as isize }
}

fn calc_orientation_hist(
    grad: &GradientMap<'_>,
    cx: usize,
    cy: usize,
    radius: isize,
    sigma: f64,
) -> [f64; 36] {
    let (h, w) = (grad.h, grad.w);
    let mut raw = [0.0f64; 36];
    let exp_scale = -1.0 / (2.0 * sigma * sigma);
    let r = radius.clamp(1, 48);
    let r_u = r as usize;
    let mut exp_lut = [0.0f64; 49];
    for (d, slot) in exp_lut.iter_mut().enumerate().take(r_u + 1) {
        let df = d as f64;
        *slot = (df * df * exp_scale).exp();
    }

    let cy_i = cy as isize;
    let cx_i = cx as isize;
    let y_min = (cy_i - r).max(1);
    let y_max = (cy_i + r).min(h as isize - 2);
    let x_min = (cx_i - r).max(1);
    let x_max = (cx_i + r).min(w as isize - 2);

    for py in y_min..=y_max {
        let dy_abs = (py - cy_i).unsigned_abs();
        let wy = exp_lut[dy_abs];
        let row = py as usize * w;
        for px in x_min..=x_max {
            let (mag, deg) = grad.at(row + px as usize);
            let mag = f64::from(mag);
            let wt = wy * exp_lut[(px - cx_i).unsigned_abs()];
            let mut ori = f64::from(deg);
            if ori < 0.0 {
                ori += 360.0;
            }
            let bin = ((ori * 0.1).round() as usize) % 36;
            raw[bin] += wt * mag;
        }
    }
    let mut smoothed = [0.0f64; 36];
    for i in 0..36 {
        let im2 = (i + 34) % 36;
        let im1 = (i + 35) % 36;
        let ip1 = (i + 1) % 36;
        let ip2 = (i + 2) % 36;
        smoothed[i] =
            (raw[im2] + raw[ip2]) / 16.0 + (raw[im1] + raw[ip1]) * 4.0 / 16.0 + raw[i] * 6.0 / 16.0;
    }
    smoothed
}

/// Narrows `[lo, hi]` to the offsets `j` where `|j * step + base| < limit` can hold, one pixel
/// wider on each side so rounding never drops a sample; callers still test every pixel.
#[inline]
fn narrow_window(lo: isize, hi: isize, step: f32, base: f32, limit: f32) -> (isize, isize) {
    if step.abs() < 1e-4 {
        return (lo, hi);
    }
    let (a, b) = ((-limit - base) / step, (limit - base) / step);
    // Float-to-int casts saturate, so far-away bounds are safe.
    (
        lo.max((a.min(b) as isize).saturating_sub(1)),
        hi.min((a.max(b) as isize).saturating_add(1)),
    )
}

fn calc_sift_descriptor(
    grad: &GradientMap<'_>,
    ptx: f64,
    pty: f64,
    ori_deg: f64,
    scl: f64,
) -> [f32; 128] {
    const D: usize = 4;
    const N_ORI: usize = 8;
    let (h, w) = (grad.h, grad.w);
    let angle_rad = (360.0 - ori_deg).to_radians();
    let cos_t = angle_rad.cos();
    let sin_t = angle_rad.sin();
    let hist_width = 3.0 * scl;
    let cos_rot = (cos_t / hist_width) as f32;
    let sin_rot = (sin_t / hist_width) as f32;
    let exp_scale = (-1.0 / (0.5 * (D as f64) * (D as f64))) as f32;
    let radius = ((hist_width * std::f64::consts::SQRT_2 * (D as f64 + 1.0) * 0.5).round() as isize)
        .min((h.max(w) / 2) as isize);

    let cx = ptx.round() as isize;
    let cy = pty.round() as isize;
    let mut hist = [0.0f64; D * D * N_ORI];

    let y_min = (cy - radius).max(1);
    let y_max = (cy + radius).min(h as isize - 2);
    let x_min = (cx - radius).max(1);
    let x_max = (cx + radius).min(w as isize - 2);
    let ori_base = (360.0 - ori_deg) as f32;
    let bins_per_deg = N_ORI as f32 / 360.0;
    let d_offset = (D as f32) * 0.5 - 0.5;
    let d_limit = D as f32;

    for py in y_min..=y_max {
        let i = (py - cy) as f32;
        let row = py as usize * w;
        let c_base = -i * sin_rot;
        let r_base = i * cos_rot;
        // Both rotated coordinates must stay within 2.5 bins of the centre.
        let half = d_limit - d_offset;
        let (j0, j1) = narrow_window(x_min - cx, x_max - cx, cos_rot, c_base, half);
        let (j0, j1) = narrow_window(j0, j1, sin_rot, r_base, half);
        for px in cx + j0..=cx + j1 {
            let j = (px - cx) as f32;
            let c_rot = j * cos_rot + c_base;
            let r_rot = j * sin_rot + r_base;
            let rbin = r_rot + d_offset;
            let cbin = c_rot + d_offset;
            if rbin <= -1.0 || rbin >= d_limit || cbin <= -1.0 || cbin >= d_limit {
                continue;
            }
            let (mag, mut ori) = grad.at(row + px as usize);
            let wt = (((c_rot * c_rot + r_rot * r_rot) * exp_scale).exp() * mag) as f64;

            if ori < 0.0 {
                ori += 360.0;
            }
            let obin = f64::from(wrap_ori_bin((ori - ori_base) * bins_per_deg));

            let r0 = floor_above_minus_one(f64::from(rbin));
            let c0 = floor_above_minus_one(f64::from(cbin));
            let o0 = obin as usize;
            let dr = rbin as f64 - r0 as f64;
            let dc = cbin as f64 - c0 as f64;
            let do_f = obin - o0 as f64;

            for dr_i in 0..2isize {
                let rr = r0 + dr_i;
                if !(0..4).contains(&rr) {
                    continue;
                }
                let wr = if dr_i == 0 { 1.0 - dr } else { dr };
                for dc_i in 0..2isize {
                    let cc = c0 + dc_i;
                    if !(0..4).contains(&cc) {
                        continue;
                    }
                    let wc = if dc_i == 0 { 1.0 - dc } else { dc };
                    let w_rc = wt * wr * wc;
                    let base = ((rr as usize) * D + (cc as usize)) * N_ORI;
                    hist[base + (o0 & 7)] += w_rc * (1.0 - do_f);
                    hist[base + ((o0 + 1) & 7)] += w_rc * do_f;
                }
            }
        }
    }

    // L2 normalize, clamp <= 0.2, re-normalize, scale by 512 matching OpenCV SIFT
    let norm1 = hist.iter().map(|&v| v * v).sum::<f64>().sqrt();
    let thr = norm1 * 0.2;
    let mut norm2_sq = 0.0f64;
    for v in &mut hist {
        if *v > thr {
            *v = thr;
        }
        norm2_sq += *v * *v;
    }
    let scale = if norm2_sq > 1e-18 {
        512.0 / norm2_sq.sqrt()
    } else {
        0.0
    };
    let mut out = [0.0f32; 128];
    for (dst, &v) in out.iter_mut().zip(hist.iter()) {
        *dst = (v * scale) as f32;
    }
    out
}

/// Converts a raw SIFT descriptor to RootSIFT (`L1`-normalize then elementwise `sqrt`).
pub fn to_rootsift(des: &[f32; 128]) -> [f32; 128] {
    let l1: f32 = des.iter().map(|v| v.max(0.0)).sum::<f32>() + 1e-7;
    let inv = 1.0 / l1;
    let mut out = [0.0f32; 128];
    for (dst, &v) in out.iter_mut().zip(des.iter()) {
        *dst = (v.max(0.0) * inv).sqrt();
    }
    out
}

/// Quantizes a RootSIFT descriptor to `u8` (`round(rdes * scale_factor).clamp(0, 255)`).
pub fn quantize_rootsift_u8(rdes: &[f32; 128], scale_factor: f32) -> [u8; 128] {
    let mut out = [0u8; 128];
    for (dst, &v) in out.iter_mut().zip(rdes.iter()) {
        *dst = (v * scale_factor).round().clamp(0.0, 255.0) as u8;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sift_detects_keypoints_on_textured_patch_and_rootsift_unit_l2() {
        let mut img = Array2::<u8>::zeros((96, 96));
        for y in 0..96 {
            for x in 0..96 {
                let checker = (((x / 12) + (y / 12)) % 2) as f64;
                let wave = ((x as f64 * 0.25).sin() * (y as f64 * 0.23).cos() + 1.0) * 0.5;
                img[[y, x]] = ((checker * 140.0 + wave * 100.0).clamp(0.0, 255.0)) as u8;
            }
        }
        let extractor = SiftExtractor::new(160, 0.008, 15.0);
        let (kps, des) = extractor.detect_and_compute(img.view(), None).unwrap();
        assert!(!kps.is_empty(), "expected SIFT keypoints on checkerboard");
        assert_eq!(kps.len(), des.len());
        let rdes = to_rootsift(&des[0]);
        let l2: f32 = rdes.iter().map(|v| v * v).sum();
        assert!((l2 - 1.0).abs() < 1e-3, "RootSIFT L2 norm^2={l2}");
        let q = quantize_rootsift_u8(&rdes, 400.0);
        assert!(q.iter().any(|&v| v > 0));
    }

    /// Textbook descriptor loop (fresh gradients, libm `floor`/`rem_euclid`): the oracle for the
    /// optimized one, which must return the same bits.
    fn reference_descriptor(img: &Array2<f32>, ptx: f64, pty: f64, ori_deg: f64, scl: f64) -> [f64; 128] {
        let (h, w) = img.dim();
        let angle = (360.0 - ori_deg).to_radians();
        let hist_width = 3.0 * scl;
        let cos_rot = (angle.cos() / hist_width) as f32;
        let sin_rot = (angle.sin() / hist_width) as f32;
        let radius = ((hist_width * std::f64::consts::SQRT_2 * 5.0 * 0.5).round() as isize)
            .min((h.max(w) / 2) as isize);
        let (cx, cy) = (ptx.round() as isize, pty.round() as isize);
        let mut hist = [0.0f64; 128];
        for py in (cy - radius).max(1)..=(cy + radius).min(h as isize - 2) {
            for px in (cx - radius).max(1)..=(cx + radius).min(w as isize - 2) {
                let (i, j) = ((py - cy) as f32, (px - cx) as f32);
                let c_rot = j * cos_rot + -i * sin_rot;
                let r_rot = j * sin_rot + i * cos_rot;
                let (rbin, cbin) = (r_rot + 1.5, c_rot + 1.5);
                if rbin <= -1.0 || rbin >= 4.0 || cbin <= -1.0 || cbin >= 4.0 {
                    continue;
                }
                let (y, x) = (py as usize, px as usize);
                let gx = img[[y, x + 1]] - img[[y, x - 1]];
                let gy = img[[y - 1, x]] - img[[y + 1, x]];
                let mag = (gx * gx + gy * gy).sqrt();
                let wt = (((c_rot * c_rot + r_rot * r_rot) * -0.125f32).exp() * mag) as f64;
                let mut ori = gy.atan2(gx).to_degrees();
                if ori < 0.0 {
                    ori += 360.0;
                }
                let obin = ((ori - (360.0 - ori_deg) as f32) * (8.0f32 / 360.0)).rem_euclid(8.0) as f64;
                let (r0, c0, o0) =
                    ((rbin as f64).floor(), (cbin as f64).floor(), obin.floor() as usize);
                let (dr, dc, dof) = (rbin as f64 - r0, cbin as f64 - c0, obin - o0 as f64);
                for (rr, wr) in [(r0 as isize, 1.0 - dr), (r0 as isize + 1, dr)] {
                    for (cc, wc) in [(c0 as isize, 1.0 - dc), (c0 as isize + 1, dc)] {
                        if (0..4).contains(&rr) && (0..4).contains(&cc) {
                            let base = (rr as usize * 4 + cc as usize) * 8;
                            hist[base + (o0 & 7)] += wt * wr * wc * (1.0 - dof);
                            hist[base + ((o0 + 1) & 7)] += wt * wr * wc * dof;
                        }
                    }
                }
            }
        }
        hist
    }

    fn finish_reference(mut hist: [f64; 128]) -> [f32; 128] {
        let thr = hist.iter().map(|&v| v * v).sum::<f64>().sqrt() * 0.2;
        let mut sq = 0.0;
        for v in &mut hist {
            *v = if *v > thr { thr } else { *v };
            sq += *v * *v;
        }
        let scale = if sq > 1e-18 { 512.0 / sq.sqrt() } else { 0.0 };
        hist.map(|v| (v * scale) as f32)
    }

    #[test]
    fn cached_gradient_descriptor_is_bit_exact_with_reference() {
        let img = Array2::from_shape_fn((90, 110), |(y, x)| {
            // Flat stripes keep zero gradients (the "not computed yet" cache value) in the window.
            if x % 23 < 4 {
                0.25
            } else {
                ((x as f32 * 0.31).sin() * (y as f32 * 0.27).cos() + ((x * 7 + y * 13) % 11) as f32 * 0.07) * 0.4
            }
        });
        let grad = GradientMap::new(&img);
        assert!(!grad.cells.is_empty());
        let uncached = GradientMap { cells: Vec::new(), ..GradientMap::new(&img) };
        for (n, ori) in [0.0, 0.1, 45.0, 89.999, 180.0, 271.3, 359.99, 360.0].into_iter().enumerate() {
            for scl in [1.6, 2.3, 3.2] {
                // Includes windows cut by every border.
                for (x, y) in [(6.2, 5.4), (55.5, 44.49), (103.0, 83.7), (31.0 + n as f64, 60.5)] {
                    let want = finish_reference(reference_descriptor(&img, x, y, ori, scl)).map(f32::to_bits);
                    for g in [&grad, &uncached] {
                        let got = calc_sift_descriptor(g, x, y, ori, scl).map(f32::to_bits);
                        assert_eq!(got, want, "ori={ori} scl={scl} at ({x}, {y})");
                    }
                }
            }
        }
        for t in [-7.999_999f32, -1e-9, -0.0, 0.0, 3.5, 7.999_999, 8.0, -8.0, 8.5] {
            assert_eq!(wrap_ori_bin(t).to_bits(), t.rem_euclid(8.0).to_bits(), "t={t}");
        }
    }

    #[test]
    fn extrema_match_a_plain_search_of_all_26_neighbours() {
        let (h, w) = (40usize, 57usize);
        // Few distinct values, so ties (which are not extrema) are common.
        let layers: Vec<Vec<f32>> = (0..6usize)
            .map(|l| {
                let mut seed = 0x9e37_79b9u32.wrapping_mul(l as u32 + 1);
                (0..h * w)
                    .map(|_| {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        ((seed >> 16) % 23) as f32 * 0.01
                    })
                    .collect()
            })
            .collect();
        let dog: Vec<Dog<'_>> = layers.windows(2).map(|p| Dog { lower: &p[0], upper: &p[1] }).collect();
        for cols in [4..w - 4, 10..13, 20..41] {
            let mut rows = ExtremaRows::new(&dog, w, cols.clone(), 4);
            let mut total = 0;
            for y in 5..h - 5 {
                rows.advance(y + 1);
                for layer in 1..=3 {
                    let want: Vec<usize> = (cols.start + 1..cols.end - 1)
                        .filter(|&x| {
                            let v = dog[layer].at(y * w + x);
                            let mut around = (0..27).filter(|&i| i != 13).map(|i| {
                                dog[layer + i / 9 - 1].at((y + i / 3 % 3 - 1) * w + x + i % 3 - 1)
                            });
                            v.abs() > 0.05
                                && if v > 0.0 { around.all(|n| v > n) } else { around.all(|n| v < n) }
                        })
                        .collect();
                    total += want.len();
                    assert_eq!(rows.find(layer, y, 0.05).collect::<Vec<_>>(), want, "layer {layer} row {y}");
                }
            }
            assert!(total > 0, "no extremum in {cols:?}");
        }
    }
}
