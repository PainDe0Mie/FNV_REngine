//! La lisière des cheveux.
//!
//! Une coiffure du jeu est une coque posée sur le crâne, et sa texture passe de pleine à vide en un ou deux
//! texels : à un pixel près, on va d'une chevelure entière à un front nu, comme sous une perruque. Une vraie
//! lisière se raréfie sur un centimètre. Mais une pointe qui pend dans le vide, elle, doit rester entière.
//! Chaque sommet apprend donc sa hauteur au-dessus du crâne, et le shader n'éclaircit que ce qui le touche
//! (`hair_alpha`).

use crate::formats::nif::NifSubMesh;

type Point = [f32; 3];

/// Hauteur, en unités, que code une opacité entière. La même dans `materials.wgsl`.
const REACH: f32 = 3.0;
/// Une coiffure grossière coupe parfois le crâne qu'elle couvre, et le front perce la frange. Un sommet à peine
/// enfoncé est relevé jusqu'à cette hauteur ; plus bas, c'est le bord qui plonge exprès.
const CLEAR: f32 = 0.22;
const SUNK: f32 = -0.45;
/// Et seulement sur la calotte, jusqu'à cinq unités sous son sommet : plus bas, une mèche relevée passerait
/// au travers de l'oreille.
const CAP: f32 = 5.0;
/// L'opacité d'un sommet loin du crâne. Jamais 255 : c'est ce que gardent les sourcils et les barbes, que
/// le shader laisse tels quels.
const DEEP: f32 = 254.0;

fn sub(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] - b[i])
}

fn dot(a: Point, b: Point) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Hauteur au-dessus du crâne, et sa normale : la distance au plan tangent du point le plus proche.
fn height(p: Point, skull: &[(Point, Point)]) -> (f32, Point) {
    let near = skull.iter().map(|&(at, normal)| (dot(sub(p, at), sub(p, at)), at, normal)).min_by(|a, b| a.0.total_cmp(&b.0));
    near.map_or((f32::MAX, [0.0; 3]), |(_, at, normal)| (dot(sub(p, at), normal), normal))
}

/// Dégage ce qui affleure, puis range dans l'opacité de chaque sommet sa hauteur au-dessus de `skull`, points et
/// normales du crâne dans le même repère.
pub(super) fn mark(hair: &mut NifSubMesh, skull: &[(Point, Point)]) {
    if skull.is_empty() {
        return;
    }
    if hair.colors.len() != hair.positions.len() {
        hair.colors = vec![[255; 4]; hair.positions.len()];
    }
    let top = skull.iter().map(|&(at, _)| at[2]).fold(f32::MIN, f32::max);
    for (color, p) in hair.colors.iter_mut().zip(&mut hair.positions) {
        let (mut h, normal) = height(*p, skull);
        if p[2] > top - CAP && (SUNK..CLEAR).contains(&h) {
            *p = std::array::from_fn(|i| p[i] + normal[i] * (CLEAR - h));
            h = CLEAR;
        }
        color[3] = ((h / REACH).clamp(0.0, 1.0) * DEEP).round() as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_learns_how_far_it_stands_from_the_skull() {
        let skull: Vec<(Point, Point)> = (0..400).map(|i| ([(i % 20) as f32 - 10.0, (i / 20) as f32 - 10.0, 0.0], [0.0, 0.0, 1.0])).collect();
        let mut hair = NifSubMesh { positions: vec![[0.3, 0.2, -1.0], [2.0, 1.0, 0.0], [1.4, 1.0, 1.5], [0.0, 0.0, 9.0]], ..Default::default() };
        mark(&mut hair, &skull);
        assert_eq!(hair.colors.iter().map(|c| c[3]).collect::<Vec<_>>(), [0, 19, 127, 254]);
        assert_eq!(hair.positions[1][2], CLEAR, "à fleur de crâne : relevé");
        assert_eq!(hair.positions[0][2], -1.0, "le bord qui plonge reste où il est");
        // Sans crâne, rien n'est touché.
        let mut alone = NifSubMesh { positions: vec![[0.0; 3]; 3], ..Default::default() };
        mark(&mut alone, &[]);
        assert!(alone.colors.is_empty());
    }
}
