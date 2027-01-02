//! Les animations améliorées des habitants : voir [`crate::game::poise`].

use super::*;
use crate::game::poise::Bearing;
use crate::game::ragdoll::Surroundings;
use crate::render::cloth::{self, Body, Job};

/// Plus loin, on ne distingue plus un pied posé d'un pied qui flotte : une trentaine de mètres.
const NEARBY: f32 = 2200.0;

impl Cast {
    /// Sonde le sol sous les pieds de ceux qui sont en scène. À appeler avant de les animer.
    pub fn feel(&mut self, eye: [f32; 3], around: Surroundings) {
        if !self.lively {
            return;
        }
        let Cast { crowd, poises, .. } = self;
        let mut feels = vec![None; poises.len()];
        for &person in crowd.on_stage() {
            let who = &crowd.people()[person];
            let near = (0..3).map(|a| (who.position[a] - eye[a]).powi(2)).sum::<f32>() < NEARBY * NEARBY;
            let up = who.presence == people::Presence::Here && who.sitting.is_none();
            feels[person] = Some((near && up).then_some(who.position));
        }
        poises.par_iter_mut().zip(feels).with_min_len(64).for_each(|(poise, feels)| match feels {
            Some(Some(feet)) => poise.feel(around, feet),
            Some(None) => poise.ground(None),
            None => {}
        });
    }

    /// Fait flotter manteaux, robes et cheveux de ceux qui sont en scène.
    pub(super) fn flutter(&mut self, renderer: &Renderer, eye: [f32; 3], poses: &[Vec<nif::NifTransform>], still: &[bool], dt: f32) {
        if !self.lively {
            self.drapery.clear();
            return;
        }
        let mut drapery = std::mem::take(&mut self.drapery);
        let bodies: Vec<Option<Body>> = self.crowd.on_stage().iter().enumerate().map(|(rank, &person)| {
            let who = &self.crowd.people()[person];
            let far = (0..3).map(|a| (who.position[a] - eye[a]).powi(2)).sum::<f32>() > cloth::NEAR * cloth::NEAR;
            if still[rank] || far || !self.rig_of(person).human {
                return None;
            }
            let alive = who.presence == people::Presence::Here && who.limp.is_none() && self.morgue.pose(person).is_none();
            let scale = who.scale.abs().max(1e-3);
            Some(Body {
                frame: corpse::frame_of(&self.statue(person).0, scale),
                wind: renderer.breeze_at(who.position),
                free: if alive && !self.crowd.is_asleep(person) { cloth::upright(self.rig_of(person), &poses[rank]) } else { 0.0 },
            })
        }).collect();
        let stage = self.crowd.on_stage();
        let jobs: Vec<Job> = self.filled.iter().flatten().filter_map(|&(rank, number)| {
            let part = &self.parts[number];
            Some(Job {
                who: self.crowd.people()[stage[rank]].reference,
                number,
                part,
                rig: &self.rigs.list[part.rig],
                world: &poses[rank],
                body: bodies[rank].as_ref()?,
            })
        }).collect();
        drapery.step(&jobs, dt);
        drop(jobs);
        self.drapery = drapery;
    }

    /// Corrige la pose d'un habitant.
    pub(super) fn enliven(&self, poise: &mut Poise, person: usize, matrix: &[[f32; 4]; 4], world: &mut [nif::NifTransform]) {
        let who = &self.crowd.people()[person];
        let Some(anatomy) = self.rig_of(person).anatomy.as_ref() else { return };
        if !self.lively || who.presence != people::Presence::Here || self.morgue.pose(person).is_some() {
            return;
        }
        let animator = self.animators.get(person).map(|(animator, _)| animator);
        let laid = who.limp.is_some() || self.crowd.is_asleep(person) || animator.is_some_and(|a| a.rising());
        let bearing = Bearing {
            afoot: who.sitting.is_none() && !laid,
            armed: animator.is_some_and(|a| a.holding()),
            stride: animator.and_then(|a| a.stride()),
            tuning: self.tuning,
        };
        poise.apply(anatomy, world, matrix, bearing, self.elapsed);
    }

    fn poise_of(&mut self, reference: u32) -> Option<&mut Poise> {
        let person = self.resident(reference)?;
        self.poises.get_mut(person)
    }

    /// De combien il est dessiné plus bas que sa position : voir [`Poise::sag`].
    pub fn sag(&self, reference: u32) -> f32 {
        match self.resident(reference).filter(|_| self.lively) {
            Some(person) => self.poises[person].sag(),
            None => 0.0,
        }
    }

    /// Un coup l'ébranle : voir [`Poise::jolt`].
    pub fn jolt(&mut self, reference: u32, point: [f32; 3], direction: [f32; 3], strength: f32) {
        if let Some(poise) = self.poise_of(reference) {
            poise.jolt(point, direction, strength);
        }
    }

    /// Il tend la main vers ce qu'il ouvre.
    pub fn reach(&mut self, reference: u32, point: [f32; 3]) {
        if let Some(poise) = self.poise_of(reference) {
            poise.reach(point, true);
        }
    }

    /// Il vise ce point : à redire à chaque image. Le combat vise un habitant à la taille, d'où il juge si
    /// la vue est libre ; le canon, lui, se pointe sur la poitrine. Le joueur est déjà visé là.
    pub(super) fn aim(&mut self, reference: u32, point: [f32; 3]) {
        const CHEST: f32 = 28.0;
        let someone = self.crowd.people().iter().any(|who| (who.position[0] - point[0]).hypot(who.position[1] - point[1]) < 1.0);
        let point = [point[0], point[1], point[2] + if someone { CHEST } else { 0.0 }];
        if let Some(poise) = self.poise_of(reference) {
            poise.aim_at(point);
        }
    }
}
