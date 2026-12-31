//! Un visage qui bouge reçoit la lumière autrement.
//!
//! Les morphes du jeu ne déplacent que les sommets. Leurs normales restaient celles du repos : une joue qu'un
//! sourire gonfle gardait l'ombre d'une joue plate, et l'expression ne se lisait qu'au contour des lèvres. Les
//! normales du modèle sont lissées à la main, on ne les remplace donc pas : on leur ajoute de combien celles de la
//! surface ont tourné.

type Point = [f32; 3];

pub(crate) struct Fold {
    /// Le premier sommet posé au même endroit : une couture de texture en a deux, et ne doit pas se voir.
    weld: Vec<u32>,
    triangles: Vec<[u32; 3]>,
    /// Les normales de la surface au repos, pesées par l'aire, au rang de `weld`.
    rest: Vec<Point>,
}

/// De combien une normale peut tourner, au plus : une vingtaine de degrés.
const MOST: f32 = 0.35;

fn unit(v: Point) -> Point {
    let length = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if length > 1e-9 { v.map(|x| x / length) } else { [0.0; 3] }
}

fn facing([a, b, c]: [Point; 3]) -> Point {
    let (u, v): (Point, Point) = (std::array::from_fn(|k| b[k] - a[k]), std::array::from_fn(|k| c[k] - a[k]));
    [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]]
}

/// De quoi travailler sans rien allouer à chaque image.
#[derive(Default)]
pub(crate) struct Bench {
    pub(super) moved: Vec<Point>,
    turned: Vec<Point>,
    gains: Vec<Point>,
}

impl Bench {
    /// Les normales de l'image, ou celles du repos si rien ne les a tournées.
    pub(super) fn turned<'a>(&'a self, normals: &'a [Point]) -> &'a [Point] {
        if self.turned.len() == normals.len() { &self.turned } else { normals }
    }

    /// Un œil roule d'un bloc : ses normales, donc ses reflets, tournent avec lui. `right` puis `up`, en radians.
    pub(super) fn roll(&mut self, normals: &[Point], [right, up]: [f32; 2]) {
        let ((s, c), (t, d)) = (right.sin_cos(), up.sin_cos());
        self.turned.clear();
        self.turned.extend(normals.iter().map(|&[x, y, z]| {
            let (y, z) = (y * d - z * t, y * t + z * d);
            [x * c + y * s, y * c - x * s, z]
        }));
    }
}

impl Fold {
    pub(crate) fn new(positions: &[Point], normals: &[Point], indices: &[u32]) -> Self {
        let mut first = std::collections::HashMap::new();
        let weld: Vec<u32> = positions.iter().enumerate()
            .map(|(i, p)| *first.entry(p.map(f32::to_bits)).or_insert(i as u32))
            .collect();
        // Selon le sens où le modèle range ses triangles, la surface regarde dehors ou dedans.
        let mut outward = 0.0;
        let mut triangles: Vec<[u32; 3]> = indices.as_chunks::<3>().0.to_vec();
        triangles.retain(|t| t.iter().all(|&i| (i as usize) < positions.len()));
        for t in &triangles {
            let face = facing(t.map(|i| positions[i as usize]));
            let normal = normals.get(t[0] as usize).copied().unwrap_or_default();
            outward += (0..3).map(|k| face[k] * normal[k]).sum::<f32>();
        }
        if outward < 0.0 {
            triangles.iter_mut().for_each(|t| t.swap(1, 2));
        }
        let mut rest = vec![[0.0; 3]; positions.len()];
        for t in &triangles {
            let face = facing(t.map(|i| positions[i as usize]));
            for &i in t {
                let sum = &mut rest[weld[i as usize] as usize];
                (0..3).for_each(|k| sum[k] += face[k]);
            }
        }
        Fold { weld, triangles, rest }
    }

    /// Les normales du visage déplacé en `bench.moved`.
    pub(super) fn turn(&self, rest: &[Point], normals: &[Point], bench: &mut Bench) {
        let Bench { moved, turned, gains } = bench;
        turned.clear();
        if moved.len() != rest.len() || self.weld.len() != rest.len() || normals.len() != rest.len() {
            return;
        }
        gains.clear();
        gains.resize(rest.len(), [0.0; 3]);
        for t in &self.triangles {
            if t.iter().all(|&i| moved[i as usize] == rest[i as usize]) {
                continue;
            }
            let (now, before) = (facing(t.map(|i| moved[i as usize])), facing(t.map(|i| rest[i as usize])));
            for &i in t {
                let gain = &mut gains[self.weld[i as usize] as usize];
                (0..3).for_each(|k| gain[k] += now[k] - before[k]);
            }
        }
        turned.extend(normals.iter().zip(&self.weld).map(|(normal, &w)| {
            let (gain, base) = (gains[w as usize], self.rest[w as usize]);
            if gain == [0.0; 3] {
                return *normal;
            }
            let (now, before) = (unit(std::array::from_fn(|k| base[k] + gain[k])), unit(base));
            // Au coin des lèvres, des triangles presque repliés se retournent d'un coup : ils y piquaient un point blanc.
            let change: Point = std::array::from_fn(|k| now[k] - before[k]);
            let size = change.iter().map(|x| x * x).sum::<f32>().sqrt();
            let held = if size > MOST { MOST / size } else { 1.0 };
            unit(std::array::from_fn(|k| normal[k] + change[k] * held))
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_raised_corner_tilts_its_neighbours_and_leaves_the_rest_alone() {
        // Deux carrés côte à côte ; le second a sa propre copie du bord, comme à une couture.
        let rest = [[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.], [1., 0., 0.], [2., 0., 0.], [2., 1., 0.], [1., 1., 0.]];
        let up = [[0.0, 0.0, 1.0]; 8];
        for indices in [[0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7], [0, 2, 1, 0, 3, 2, 4, 6, 5, 4, 7, 6]] {
            let fold = Fold::new(&rest, &up, &indices);
            let mut bench = Bench { moved: rest.to_vec(), ..Default::default() };
            fold.turn(&rest, &up, &mut bench);
            assert_eq!(bench.turned(&[]).len(), 0);
            assert_eq!(bench.turned(&up), &up);
            bench.moved[5][2] = 0.5;
            fold.turn(&rest, &up, &mut bench);
            let turned = bench.turned(&up);
            assert_eq!(turned[3], up[0], "l'autre bout ne bouge pas");
            assert_eq!(turned[1], turned[4], "la couture reste fermée");
            assert!(turned[5][0] < -0.2 && turned[5][2] > 0.5, "{:?}", turned[5]);
        }
    }
}
