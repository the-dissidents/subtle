/// Four-point text box in image pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quad {
    pub points: [[f32; 2]; 4],
}

impl Quad {
    #[must_use]
    pub const fn new(points: [[f32; 2]; 4]) -> Self {
        Self { points }
    }

    #[must_use]
    pub fn from_xyxy(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self {
            points: [[x0, y0], [x1, y0], [x1, y1], [x0, y1]],
        }
    }

    pub fn scale(&mut self, ratio_w: f32, ratio_h: f32) {
        for point in &mut self.points {
            point[0] *= ratio_w;
            point[1] *= ratio_h;
        }
    }

    pub fn clip(&mut self, width: u32, height: u32) {
        let max_x = width.saturating_sub(1) as f32;
        let max_y = height.saturating_sub(1) as f32;
        for point in &mut self.points {
            point[0] = point[0].clamp(0.0, max_x);
            point[1] = point[1].clamp(0.0, max_y);
        }
    }

    #[must_use]
    pub fn axis_aligned_bounds(&self) -> (u32, u32, u32, u32) {
        let min_x = self
            .points
            .iter()
            .map(|p| p[0])
            .fold(f32::INFINITY, f32::min)
            .floor()
            .max(0.0) as u32;
        let min_y = self
            .points
            .iter()
            .map(|p| p[1])
            .fold(f32::INFINITY, f32::min)
            .floor()
            .max(0.0) as u32;
        let max_x = self
            .points
            .iter()
            .map(|p| p[0])
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .max(0.0) as u32;
        let max_y = self
            .points
            .iter()
            .map(|p| p[1])
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .max(0.0) as u32;
        (min_x, min_y, max_x, max_y)
    }

    #[must_use]
    pub fn ordered(self) -> Self {
        Self {
            points: order_like_get_mini_boxes(self.points),
        }
    }

    pub fn order_clockwise_in_place(&mut self) {
        self.points = order_points_clockwise(self.points);
    }

    #[must_use]
    pub fn crop_width(&self) -> u32 {
        self.width_f32().floor().max(1.0) as u32
    }

    #[must_use]
    pub fn crop_height(&self) -> u32 {
        self.height_f32().floor().max(1.0) as u32
    }

    #[must_use]
    pub fn width_f32(&self) -> f32 {
        let top = distance(self.points[0], self.points[1]);
        let bottom = distance(self.points[3], self.points[2]);
        top.max(bottom)
    }

    #[must_use]
    pub fn height_f32(&self) -> f32 {
        let left = distance(self.points[0], self.points[3]);
        let right = distance(self.points[1], self.points[2]);
        left.max(right)
    }

    #[must_use]
    pub fn short_side(&self) -> f32 {
        self.width_f32().min(self.height_f32())
    }
}

fn order_like_get_mini_boxes(mut points: [[f32; 2]; 4]) -> [[f32; 2]; 4] {
    points.sort_by(|a, b| a[0].total_cmp(&b[0]));

    let (index_1, index_4) = if points[1][1] > points[0][1] {
        (0, 1)
    } else {
        (1, 0)
    };
    let (index_2, index_3) = if points[3][1] > points[2][1] {
        (2, 3)
    } else {
        (3, 2)
    };

    [
        points[index_1],
        points[index_2],
        points[index_3],
        points[index_4],
    ]
}

fn order_points_clockwise(mut points: [[f32; 2]; 4]) -> [[f32; 2]; 4] {
    points.sort_by(|a, b| a[0].total_cmp(&b[0]));

    let mut left_most = [points[0], points[1]];
    let mut right_most = [points[2], points[3]];
    left_most.sort_by(|a, b| a[1].total_cmp(&b[1]));
    right_most.sort_by(|a, b| a[1].total_cmp(&b[1]));

    [left_most[0], right_most[0], right_most[1], left_most[1]]
}

fn distance(a: [f32; 2], b: [f32; 2]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    (dx * dx + dy * dy).sqrt()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Point {
    pub(crate) x: f32,
    pub(crate) y: f32,
}

impl Point {
    pub(crate) fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

pub(crate) fn min_area_rect(points: &[Point]) -> Option<Quad> {
    if points.len() < 3 {
        return None;
    }

    let hull = convex_hull(points);
    if hull.len() < 3 {
        return None;
    }

    // Approximation of OpenCV minAreaRect: check each convex hull edge as a
    // candidate rectangle orientation and keep the minimum-area projection.
    let mut best: Option<RotatedRect> = None;
    for i in 0..hull.len() {
        let p0 = hull[i];
        let p1 = hull[(i + 1) % hull.len()];
        let angle = (p1.y - p0.y).atan2(p1.x - p0.x);
        let (sin, cos) = angle.sin_cos();

        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for p in &hull {
            let x = p.x * cos + p.y * sin;
            let y = -p.x * sin + p.y * cos;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }

        let width = max_x - min_x;
        let height = max_y - min_y;
        if width <= f32::EPSILON || height <= f32::EPSILON {
            continue;
        }

        let area = width * height;
        let rect = RotatedRect {
            angle,
            min_x,
            min_y,
            max_x,
            max_y,
            area,
        };
        if best.as_ref().is_none_or(|b| rect.area < b.area) {
            best = Some(rect);
        }
    }

    best.map(|rect| rect.to_quad())
}

struct RotatedRect {
    angle: f32,
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    area: f32,
}

impl RotatedRect {
    fn to_quad(&self) -> Quad {
        let (sin, cos) = self.angle.sin_cos();
        let corners = [
            (self.min_x, self.min_y),
            (self.max_x, self.min_y),
            (self.max_x, self.max_y),
            (self.min_x, self.max_y),
        ];
        let points = corners.map(|(x, y)| [x * cos - y * sin, x * sin + y * cos]);
        Quad::new(points).ordered()
    }
}

pub(crate) fn unclip_quad(quad: &Quad, unclip_ratio: f32) -> Option<Vec<Point>> {
    let points = quad
        .points
        .iter()
        .map(|point| Point::new(point[0], point[1]))
        .collect::<Vec<_>>();
    let area = polygon_area(&points);
    let perimeter = polygon_perimeter(&points);
    if area <= f32::EPSILON || perimeter <= f32::EPSILON {
        return None;
    }
    let distance = area * unclip_ratio / perimeter;
    offset_convex_polygon(&points, distance)
}

pub(crate) fn polygon_area(points: &[Point]) -> f32 {
    signed_polygon_area(points).abs()
}

pub(crate) fn polygon_perimeter(points: &[Point]) -> f32 {
    if points.len() < 2 {
        return 0.0;
    }
    let mut perimeter = 0.0;
    for i in 0..points.len() {
        perimeter += distance_pt(points[i], points[(i + 1) % points.len()]);
    }
    perimeter
}

fn signed_polygon_area(points: &[Point]) -> f32 {
    if points.len() < 3 {
        return 0.0;
    }
    let mut area = 0.0;
    for i in 0..points.len() {
        let p0 = points[i];
        let p1 = points[(i + 1) % points.len()];
        area += p0.x * p1.y - p1.x * p0.y;
    }
    area * 0.5
}

#[allow(clippy::similar_names)]
fn offset_convex_polygon(points: &[Point], distance: f32) -> Option<Vec<Point>> {
    if points.len() < 3 {
        return None;
    }
    let orientation = signed_polygon_area(points).signum();
    if orientation == 0.0 {
        return None;
    }

    let shifted_edges = (0..points.len())
        .filter_map(|i| {
            let p0 = points[i];
            let p1 = points[(i + 1) % points.len()];
            let edge_dx = p1.x - p0.x;
            let edge_dy = p1.y - p0.y;
            let len = (edge_dx * edge_dx + edge_dy * edge_dy).sqrt();
            if len <= f32::EPSILON {
                return None;
            }
            let normal = if orientation > 0.0 {
                Point::new(edge_dy / len, -edge_dx / len)
            } else {
                Point::new(-edge_dy / len, edge_dx / len)
            };
            Some((
                Point::new(p0.x + normal.x * distance, p0.y + normal.y * distance),
                Point::new(p1.x + normal.x * distance, p1.y + normal.y * distance),
            ))
        })
        .collect::<Vec<_>>();

    if shifted_edges.len() != points.len() {
        return None;
    }

    let mut out = Vec::with_capacity(points.len());
    for i in 0..shifted_edges.len() {
        let prev = shifted_edges[(i + shifted_edges.len() - 1) % shifted_edges.len()];
        let cur = shifted_edges[i];
        if let Some(intersection) = line_intersection(prev.0, prev.1, cur.0, cur.1) {
            out.push(intersection);
        } else {
            out.push(Point::new(
                prev.1.x.midpoint(cur.0.x),
                prev.1.y.midpoint(cur.0.y),
            ));
        }
    }
    Some(out)
}

fn convex_hull(points: &[Point]) -> Vec<Point> {
    let mut pts = points.to_vec();
    pts.sort_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y)));
    pts.dedup_by(|a, b| (a.x - b.x).abs() < 1e-3 && (a.y - b.y).abs() < 1e-3);
    if pts.len() <= 1 {
        return pts;
    }

    let mut lower = Vec::new();
    for p in &pts {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], *p) <= 0.0 {
            lower.pop();
        }
        lower.push(*p);
    }

    let mut upper = Vec::new();
    for p in pts.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], *p) <= 0.0 {
            upper.pop();
        }
        upper.push(*p);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

fn cross(o: Point, a: Point, b: Point) -> f32 {
    (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x)
}

fn distance_pt(a: Point, b: Point) -> f32 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    (dx * dx + dy * dy).sqrt()
}

fn line_intersection(a0: Point, a1: Point, b0: Point, b1: Point) -> Option<Point> {
    let r = Point::new(a1.x - a0.x, a1.y - a0.y);
    let s = Point::new(b1.x - b0.x, b1.y - b0.y);
    let denominator = r.x * s.y - r.y * s.x;
    if denominator.abs() <= f32::EPSILON {
        return None;
    }
    let t = ((b0.x - a0.x) * s.y - (b0.y - a0.y) * s.x) / denominator;
    Some(Point::new(a0.x + t * r.x, a0.y + t * r.y))
}
