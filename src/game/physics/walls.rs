//! Le décor vu par un objet libre : les triangles qui l'entourent, relevés une fois pour toutes.
//!
//! Une coque du jeu compte jusqu'à des milliers de triangles, et chaque coin d'une boîte la rouvrait
//! tout entière à chaque passe de chaque sous-pas : 256 recherches et 64 rayons par objet et par
//! image. Six caisses contre un bâtiment suffisaient à faire tomber le jeu sous trente images par
//! seconde. L'objet garde maintenant les triangles à sa portée, et ne les relève que quand il s'en est
//! éloigné, ou qu'une porte voisine a tourné.

use super::*;

/// La marge autour d'un objet dans laquelle on relève les triangles, et ce qu'il peut en consommer.
const MARGIN: f32 = 32.0;

/// Un triangle du décor, sa normale et sa boîte.
#[derive(Debug, Clone, Copy)]
pub(super) struct Facet {
    corners: [[f32; 3]; 3],
    normal: [f32; 3],
    low: [f32; 3],
    high: [f32; 3],
}

/// Les triangles proches d'un objet, et la sphère où l'on est sûr de les avoir tous.
#[derive(Debug, Default)]
pub(super) struct Walls {
    facets: Vec<Facet>,
    around: Option<([f32; 3], f32)>,
    /// L'état du monde au relevé, puis celui des seuls voisins.
    revision: u64,
    outline: u64,
}

/// Un appui : la normale sort du décor.
#[derive(Debug, Clone, Copy)]
pub(super) struct Touch {
    pub point: [f32; 3],
    pub normal: [f32; 3],
    pub depth: f32,
}

impl Facet {
    fn new(corners: [[f32; 3]; 3]) -> Option<Self> {
        let normal = cross(sub(corners[1], corners[0]), sub(corners[2], corners[0]));
        let area = dot(normal, normal).sqrt();
        (area > 1e-6).then(|| Self {
            corners,
            normal: scaled(normal, 1.0 / area),
            low: std::array::from_fn(|a| corners[0][a].min(corners[1][a]).min(corners[2][a])),
            high: std::array::from_fn(|a| corners[0][a].max(corners[1][a]).max(corners[2][a])),
        })
    }

    fn within(&self, at: [f32; 3], reach: f32) -> bool {
        (0..3).all(|a| self.low[a] <= at[a] + reach && self.high[a] >= at[a] - reach)
    }

    /// À quelle part de son chemin le segment traverse le triangle.
    fn crossed(&self, from: [f32; 3], to: [f32; 3]) -> Option<f32> {
        let above = dot(sub(from, self.corners[0]), self.normal);
        let below = dot(sub(to, self.corners[0]), self.normal);
        if above * below > 0.0 || above == below {
            return None;
        }
        let share = above / (above - below);
        let at = add(from, scaled(sub(to, from), share));
        let inside = (0..3).all(|k| {
            let (a, b) = (self.corners[k], self.corners[(k + 1) % 3]);
            dot(cross(sub(b, a), sub(at, a)), self.normal) >= -1e-3
        });
        inside.then_some(share)
    }
}

impl Walls {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    /// Relève les triangles, si ceux qu'on a ne couvrent plus ce que l'objet atteindra d'ici `travel`,
    /// ou si le décor a changé autour de lui. Une porte qui tourne à l'autre bout du monde ne coûte
    /// que la comparaison des voisins, pas la relecture de leurs triangles.
    pub(super) fn gather(&mut self, solid: &CollisionWorld, sill: Option<Pane>, at: [f32; 3], radius: f32, travel: f32) {
        let needed = radius + travel + CONTACT_RADIUS;
        let revision = solid.revision();
        if let Some((from, reach)) = self.around
            && distance2(from, at).sqrt() + needed <= reach
            && (self.revision == revision || self.outline == solid.outline_near(from, reach))
        {
            self.revision = revision;
            return;
        }
        let reach = needed + MARGIN;
        let mut found = Vec::new();
        solid.triangles_near(at, reach, &mut found);
        self.facets.clear();
        self.facets.extend(found.into_iter().chain(sill.into_iter().flatten()).filter_map(Facet::new));
        self.around = Some((at, reach));
        (self.revision, self.outline) = (revision, solid.outline_near(at, reach));
    }

    /// La part du chemin de `from` à `to` libre de tout obstacle.
    pub(super) fn clear_way(&self, from: [f32; 3], to: [f32; 3]) -> Option<f32> {
        self.facets.iter().filter_map(|facet| facet.crossed(from, to)).min_by(f32::total_cmp)
    }
}

impl Solid {
    /// Ce que cette boîte touche du décor : ses coins contre les faces, et les arêtes du décor contre
    /// elle. Sans les secondes, une planche posée en travers d'une rambarde la traversait.
    pub(super) fn touches(&self, walls: &Walls, ground: Option<&HeightField>, out: &mut Vec<Touch>) {
        out.clear();
        let reach = self.radius + CONTACT_RADIUS;
        let mut close: [Option<&Facet>; 48] = [None; 48];
        let mut count = 0;
        for facet in &walls.facets {
            if !facet.within(self.position, reach) {
                continue;
            }
            let away = dot(sub(self.position, facet.corners[0]), facet.normal).abs();
            if away <= self.extent(facet.normal) + CONTACT_RADIUS && count < close.len() {
                close[count] = Some(facet);
                count += 1;
            }
        }
        let close = &close[..count];

        for corner in self.feelers() {
            let point = add(self.position, rotate(&self.rotation, corner));
            // Le relief d'abord : c'est le sol de la Mojave, celui que 80 % des objets touchent.
            if let Some(ground) = ground
                && let Some(height) = ground.height_at(point[0], point[1])
                && point[2] < height
            {
                out.push(Touch { point, normal: ground_normal(ground, point, height), depth: height - point[2] });
            }
            // Puis le décor solide : planchers, tables, rochers — tout ce qui passe au-dessus.
            let mut best: Option<Touch> = None;
            for facet in close.iter().flatten().filter(|f| f.within(point, CONTACT_RADIUS)) {
                let gap = sub(point, closest_on_triangle(point, &facet.corners));
                let far = dot(gap, gap).sqrt();
                if far >= CONTACT_RADIUS {
                    continue;
                }
                // Pile sur la face, c'est le corps qui dit de quel côté ressortir.
                let normal = match far > 1e-3 {
                    true => scaled(gap, 1.0 / far),
                    false => scaled(facet.normal, 1.0f32.copysign(dot(sub(self.position, point), facet.normal))),
                };
                let depth = CONTACT_RADIUS - far;
                if best.is_none_or(|b| depth > b.depth) {
                    best = Some(Touch { point, normal, depth });
                }
            }
            out.extend(best);
        }
        for facet in close.iter().flatten() {
            for k in 0..3 {
                out.extend(self.pierced(facet.corners[k], facet.corners[(k + 1) % 3]));
            }
        }
    }

    /// L'arête `a`–`b` traverse-t-elle la boîte ? L'appui est au milieu de ce qui y entre.
    fn pierced(&self, a: [f32; 3], b: [f32; 3]) -> Option<Touch> {
        let inward = |p: [f32; 3]| -> [f32; 3] {
            let d = sub(p, self.position);
            std::array::from_fn(|i| self.rotation[0][i] * d[0] + self.rotation[1][i] * d[1] + self.rotation[2][i] * d[2])
        };
        let (from, to) = (inward(a), inward(b));
        let way = sub(to, from);
        let (mut enter, mut leave) = (0.0f32, 1.0f32);
        for i in 0..3 {
            if way[i].abs() < 1e-6 {
                if from[i].abs() >= self.half[i] {
                    return None;
                }
                continue;
            }
            let (s, t) = ((-self.half[i] - from[i]) / way[i], (self.half[i] - from[i]) / way[i]);
            (enter, leave) = (enter.max(s.min(t)), leave.min(s.max(t)));
            if enter >= leave {
                return None;
            }
        }
        let middle = add(from, scaled(way, 0.5 * (enter + leave)));
        let axis = (0..3).min_by(|&i, &j| {
            (self.half[i] - middle[i].abs()).total_cmp(&(self.half[j] - middle[j].abs()))
        })?;
        // Une arête au cœur de l'objet ne dit plus par où elle est entrée.
        let depth = self.half[axis] - middle[axis].abs();
        if depth <= 0.0 || depth > 0.8 * self.half[axis] {
            return None;
        }
        let mut out = [0.0; 3];
        out[axis] = -1.0f32.copysign(middle[axis]);
        Some(Touch {
            point: add(self.position, rotate(&self.rotation, middle)),
            normal: rotate(&self.rotation, out),
            depth,
        })
    }
}

/// Le point d'un triangle le plus proche de `p` (Ericson, *Real-Time Collision Detection*, 5.1.5).
fn closest_on_triangle(p: [f32; 3], [a, b, c]: &[[f32; 3]; 3]) -> [f32; 3] {
    let (ab, ac, ap) = (sub(*b, *a), sub(*c, *a), sub(p, *a));
    let (d1, d2) = (dot(ab, ap), dot(ac, ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return *a;
    }
    let bp = sub(p, *b);
    let (d3, d4) = (dot(ab, bp), dot(ac, bp));
    if d3 >= 0.0 && d4 <= d3 {
        return *b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return add(*a, scaled(ab, d1 / (d1 - d3)));
    }
    let cp = sub(p, *c);
    let (d5, d6) = (dot(ab, cp), dot(ac, cp));
    if d6 >= 0.0 && d5 <= d6 {
        return *c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return add(*a, scaled(ac, d2 / (d2 - d6)));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && d4 - d3 >= 0.0 && d5 - d6 >= 0.0 {
        return add(*b, scaled(sub(*c, *b), (d4 - d3) / ((d4 - d3) + (d5 - d6))));
    }
    let k = 1.0 / (va + vb + vc);
    add(*a, add(scaled(ab, vb * k), scaled(ac, vc * k)))
}
