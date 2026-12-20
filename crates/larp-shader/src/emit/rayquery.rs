//! The synthetic instructions of [`super::super::sites`](crate::emit::sites) as inline DXIL ray queries
//! (`AllocateRayQuery`, `TraceRayInline`, `Proceed`, `CommittedStatus`), and the counting
//! of the sites with a candidate body (diagnostics builds).
//!
//! The query of a site without a candidate body, under the instruction's lane guard:
//!
//! ```text
//! ray valid (no NaN among t min, t max, origin, direction; t min <= t max):
//!     q = AllocateRayQuery(flags); TraceRayInline(q, structure, flags, mask, ray)
//!     while Proceed(q) {}      (triangles only, all opaque: no candidate to look at)
//!     hit = CommittedStatus(q) == triangle
//!     t = CommittedRayT(q)    (when an output gives it)
//! else: a miss
//! ```
//!
//! A site with a candidate body is a loop the program's own control flow makes
//! ([`sites`]' substitution); each synthetic instruction of it does one step, under its
//! lane guard:
//!
//! ```text
//! E (Trace):          q = AllocateRayQuery(flags); traced = guard and ray valid;
//!                     where traced: TraceRayInline(q, ...)
//! P (Proceed):        flag = traced and Proceed(q)        (in every lane)
//! P' (Candidate):     candidate registers and fields from q's candidate getters -> C
//! J (Commit):         where the decision register holds a commit value:
//!                     CommitNonOpaqueTriangleHit(q)        -> P
//! X' (Committed):     outputs and committed fields from q's committed getters, the
//!                     outputs' values at E where it missed -> X
//! ```

use super::super::sites::{self, Kind, Meaning, RTAS_VIEWS, SLOT_RT_COUNTS, SLOT_RTAS, SAMPLE_DWORDS, SAMPLE_SITES, SAMPLES_AT, SAMPLES_KEPT, SITE_SAMPLES, SPARES, Synthetic, Tmin, USER_RTAS};
use super::{Attr, Bin, Cast, Inst, Lower, Reg, Shader, Term, V, Why, pred};
use crate::native::RootType;

/// `RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES` (`0x200`): all BLASes built by
/// `larp-gpu::rt` contain triangle geometry only (no procedural AABBs), so
/// setting this static flag lets the GPU driver/RT cores take the hardware
/// triangle-only traversal fast path.
const RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES: u32 = 0x200;

/// What [`Lower::ray_query`] gives.
struct Traced {
    /// Whether it hit (false in lanes it does not run).
    hit: V,
    /// The committed t (0 where it did not hit), when the site gives it.
    t: Option<V>,
}

/// A site's structure and ray ([`Lower::site_ray`]).
struct Ray {
    handle: V,
    tmax: V,
    origin: [V; 3],
    direction: [V; 3],
    tmin: V,
    /// As dwords: origin, direction, t min, t max.
    ray: [V; 8],
}

/// Validate, trace and sample the same interval in both traversal paths.
/// Ordered <= maps -0 to +0 and leaves NaNs for ray_valid to reject.
pub(super) fn clamp_tmin(s: &mut super::Shader, c: usize, bits: V) -> V {
    let t = s.m.cast(c, Cast::Bitcast, bits, s.t.f32);
    let zero = s.m.f32(0);
    let non_positive = s.m.cmp(c, pred::OLE, t, zero);
    let zero_bits = s.m.i32(0);
    s.m.select(c, non_positive, zero_bits, bits)
}

/// The query of a site with a candidate body, from its trace at E to its committed hit at
/// X' ([`Kind::Trace`]).
pub(super) struct OpenQuery {
    rq: V,
    /// Whether the lane traced (in E's guard, with a valid ray).
    traced: V,
    /// The ray as traced, as dwords: origin, direction, t min, t max.
    ray: [V; 8],
}

impl<'a> Lower<'a> {
    /// A synthetic instruction of [`sites`].
    pub(super) fn synthetic(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic) -> Result<(), Why> {
        let site = sites::site(s.site).ok_or("a ray-query site not in the table")?;
        if sites::force_miss() {
            return self.ray_miss(inst, b, i, s.kind, site);
        }
        match s.kind {
            Kind::Init => {
                let zero = self.s.m.i32(0);
                for k in 0..SPARES {
                    self.write_placed(inst, Reg::V(s.spare + k), zero, None);
                }
                Ok(())
            }
            Kind::Query => {
                let guard = self.guard(b, i)?;
                let q = self.ray_query(inst, s, site, guard)?;
                for &(reg, meaning) in site.outputs {
                    let v = self.output(inst, reg, meaning, q.hit, q.t)?;
                    self.write_placed(inst, Reg::V(reg), v, guard);
                }
                Ok(())
            }
            Kind::Trace => self.ray_trace(inst, b, i, s, site),
            Kind::Proceed => self.ray_proceed(inst, s),
            Kind::Candidate => self.ray_candidate(inst, b, i, s, site),
            Kind::Commit => self.ray_commit(inst, b, i, s, site),
            Kind::Committed => self.ray_committed(inst, b, i, s, site),
        }
    }

    /// No handle, trace, candidate or diagnostics. Substitution normally folds the
    /// whole loop to Query. Also lower an already expanded loop safely: Proceed
    /// clears every lane, including lanes outside EXEC, so none enters the body.
    fn ray_miss(&mut self, inst: &Inst, b: usize, i: usize, kind: Kind, site: &sites::Site) -> Result<(), Why> {
        let guard = match kind {
            Kind::Trace | Kind::Commit => return Ok(()),
            Kind::Init | Kind::Proceed => None,
            Kind::Query | Kind::Candidate | Kind::Committed => self.guard(b, i)?,
        };
        let zero = self.s.m.i32(0);
        for &(reg, _) in &inst.writes {
            // Only committed t, hit kind and barycentrics keep their entry
            // bits. Hit/instance, iteration count and all field defaults are 0.
            let value = if matches!(kind, Kind::Query | Kind::Committed)
                && site.meaning(reg).is_some_and(Meaning::reads_entry)
            {
                let entry = inst.read(reg).ok_or("an unread ray-query miss output")?;
                self.i32_of(entry)?
            } else {
                zero
            };
            self.write_placed(inst, reg, value, guard);
        }
        Ok(())
    }

    /// The value of output `reg` with this meaning after the query: `hit` and the committed
    /// t (when the site gives it), the register's value at E read from `inst`.
    fn output(&mut self, inst: &Inst, reg: u8, meaning: Meaning, hit: V, t: Option<V>) -> Result<V, Why> {
        let (one, zero) = (self.s.m.i32(1), self.s.m.i32(0));
        Ok(match meaning {
            Meaning::Hit => self.s.m.select(self.cur, hit, one, zero),
            Meaning::Zero => zero,
            Meaning::CommittedTOrEntry => {
                let entry = inst.read(Reg::V(reg)).ok_or("an unread committed-t output")?;
                let entry = self.i32_of(entry)?;
                let t = t.ok_or("a committed-t output without the query's t")?;
                let t = self.as_int(t);
                self.s.m.select(self.cur, hit, t, entry)
            }
            _ => return Err("an output a query without a candidate body cannot give"),
        })
    }

    /// The query of site `s` in the lanes `guard` lets through ([`Traced`]). Ends in a block
    /// of its own (`self.cur`).
    fn ray_query(&mut self, inst: &Inst, s: Synthetic, site: &sites::Site, guard: Option<V>) -> Result<Traced, Why> {
        let Ray { handle, tmax, origin, direction, tmin, ray: _ } = self.site_ray(inst, s, site)?;
        let (i1, i32t, f32t, void) = (self.s.t.i1, self.s.t.i32, self.s.t.f32, self.s.t.void);
        let fls = self.s.m.bool(false);
        let no_t = self.s.m.f32(0);
        let gate = self.begin_guarded(guard);
        let c = self.cur;
        let valid = self.ray_valid(tmin, tmax, origin, direction);
        let (trace, walk, done, join) =
            (self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(valid, trace, join));
        let flags = self.s.m.i32(site.flags | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES);
        let rq = self.s.op(trace, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[flags]);
        let mask = self.s.m.i32(site.mask);
        let mut args = vec![rq, handle, flags, mask];
        args.extend(origin);
        args.push(tmin);
        args.extend(direction);
        args.push(tmax);
        self.s.op(trace, "rayQuery_TraceRayInline", Attr::NoUnwind, void, 179, &args);
        self.s.m.terminate(trace, Term::Br(walk));
        // Every candidate is an opaque triangle: nothing to decide between the steps.
        let more = self.s.op(walk, "rayQuery_Proceed.i1", Attr::NoUnwind, i1, 180, &[rq]);
        self.s.m.terminate(walk, Term::CondBr(more, walk, done));
        let status = self.s.op(done, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 184, &[rq]);
        // (COMMITTED_TRIANGLE_HIT)
        let one = self.s.m.i32(1);
        let hit = self.s.m.cmp(done, pred::EQ, status, one);
        // (CommittedRayT)
        let t = site.needs_t().then(|| self.s.op(done, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 200, &[rq]));
        self.s.m.terminate(done, Term::Br(join));
        self.cur = join;
        let phi = self.s.m.phi(join, i1);
        self.s.m.set_phi(phi, vec![(hit, done), (fls, c)]);
        let mut values = vec![(phi, fls)];
        if let Some(t) = t {
            let phi_t = self.s.m.phi(join, f32t);
            self.s.m.set_phi(phi_t, vec![(t, done), (no_t, c)]);
            values.push((phi_t, no_t));
        }
        let out = self.end_guarded(gate, &values);
        Ok(Traced { hit: out[0], t: t.map(|_| out[1]) })
    }

    /// The structure site `s` traces against and its ray, as `inst` (at E) reads them.
    fn site_ray(&mut self, inst: &Inst, s: Synthetic, site: &sites::Site) -> Result<Ray, Why> {
        let k = sites::view_slot(s.site).ok_or("a ray-query site not in the table")?;
        if k >= u32::from(RTAS_VIEWS) {
            return Err("more structure views in a program than structure slots");
        }
        // The structure the site's view names: the host's, bound at `t<SLOT_RTAS + k>`; the
        // user-data dword tells the host which view that is.
        let (slot, dword) = self.rtas_view(site.view)?;
        self.host_word(RootType::Other(USER_RTAS + k), slot, dword);
        let handle = self.s.rtas_handle(SLOT_RTAS + k as u8);
        let mut bits = Vec::with_capacity(8);
        for &r in &site.ray {
            let v = inst.read(Reg::V(r)).ok_or("an unread ray register")?;
            bits.push(self.i32_of(v)?);
        }
        let tmin_bits = match site.tmin {
            Tmin::Const(f) => self.s.m.i32(if f <= 0.0 { 0 } else { f.to_bits() }),
            Tmin::Reg { reg, .. } => {
                let v = inst.read(Reg::V(reg)).ok_or("an unread t min register")?;
                let bits = self.i32_of(v)?;
                clamp_tmin(&mut self.s, self.cur, bits)
            }
        };
        bits.push(tmin_bits);
        let x: Vec<V> = bits.iter().map(|&b| self.as_float(b)).collect();
        Ok(Ray {
            handle,
            tmax: x[0],
            origin: [x[1], x[2], x[3]],
            direction: [x[4], x[5], x[6]],
            tmin: x[7],
            // (as samples keep it: origin, direction, t min, t max)
            ray: [bits[1], bits[2], bits[3], bits[4], bits[5], bits[6], bits[7], bits[0]],
        })
    }

    /// Whether the ray is valid: every input ordered, t min <= t max (in `self.cur`).
    fn ray_valid(&mut self, tmin: V, tmax: V, origin: [V; 3], direction: [V; 3]) -> V {
        let c = self.cur;
        let mut valid = self.s.m.cmp(c, pred::OLE, tmin, tmax);
        for &v in origin.iter().chain(&direction) {
            let ordered = self.s.m.cmp(c, pred::ORD, v, v);
            valid = self.s.m.bin(c, Bin::And, valid, ordered);
        }
        valid
    }

    /// The root parameter slot and table dword of the structure view the scalar load at
    /// `offset` reads (as `Self::view_address` takes it).
    fn rtas_view(&mut self, offset: usize) -> Result<(u8, u32), Why> {
        let at = self
            .x
            .p
            .blocks
            .iter()
            .enumerate()
            .find_map(|(b, block)| block.insts.iter().position(|i| i.machine.offset == offset).map(|i| (b, i)))
            .ok_or("a ray-query site's structure view load is gone")?;
        let a = self.scalar.get(&at).copied().ok_or("an untracked structure view load")?;
        let rp = *self.x.native.layout.get(a.param).ok_or("a structure view not in a table")?;
        if rp.root != RootType::Table || a.dynamic.is_some() || a.offset % 32 != 0 {
            return Err("a structure view not at a fixed place of a table");
        }
        Ok((rp.slot, a.offset / 4))
    }

    /// A site with a candidate body, at E: allocates its query and traces the ray in the
    /// lanes of the guard whose ray is valid; diagnostics builds count them.
    fn ray_trace(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic, site: &sites::Site) -> Result<(), Why> {
        let guard = self.guard(b, i)?;
        let Ray { handle, tmax, origin, direction, tmin, ray } = self.site_ray(inst, s, site)?;
        let (i32t, void) = (self.s.t.i32, self.s.t.void);
        let c = self.cur;
        let flags = self.s.m.i32(site.flags | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES);
        let rq = self.s.op(c, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[flags]);
        let valid = self.ray_valid(tmin, tmax, origin, direction);
        let traced = match guard {
            Some(g) => self.s.m.bin(c, Bin::And, g, valid),
            None => valid,
        };
        let (trace, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(traced, trace, join));
        let mask = self.s.m.i32(site.mask);
        let mut args = vec![rq, handle, flags, mask];
        args.extend(origin);
        args.push(tmin);
        args.extend(direction);
        args.push(tmax);
        self.s.op(trace, "rayQuery_TraceRayInline", Attr::NoUnwind, void, 179, &args);
        if sites::counted() {
            self.body_count(trace, s, 0);
        }
        self.s.m.terminate(trace, Term::Br(join));
        self.cur = join;
        self.ray_queries.insert(s.site, OpenQuery { rq, traced, ray });
        Ok(())
    }

    /// The query of a site with a candidate body (its [`Kind::Trace`] came first: E
    /// dominates the loop).
    fn open_query(&self, s: Synthetic) -> Result<(V, V, [V; 8]), Why> {
        let q = self.ray_queries.get(&s.site).ok_or("a ray query used before its trace")?;
        Ok((q.rq, q.traced, q.ray))
    }

    /// At the loop head: the proceed flag, 1 where the query has a candidate (in the lanes
    /// that traced), else 0, in every lane; diagnostics builds count the candidates.
    fn ray_proceed(&mut self, inst: &Inst, s: Synthetic) -> Result<(), Why> {
        let (rq, traced, _) = self.open_query(s)?;
        let (i1, i32t) = (self.s.t.i1, self.s.t.i32);
        let c = self.cur;
        let (step, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(traced, step, join));
        let more = self.s.op(step, "rayQuery_Proceed.i1", Attr::NoUnwind, i1, 180, &[rq]);
        let fls = self.s.m.bool(false);
        let mut into = vec![(fls, c), (more, step)];
        if sites::counted() {
            let count = self.s.m.new_block();
            self.s.m.terminate(step, Term::CondBr(more, count, join));
            self.body_count(count, s, 1);
            self.s.m.terminate(count, Term::Br(join));
            into.push((more, count));
        } else {
            self.s.m.terminate(step, Term::Br(join));
        }
        self.cur = join;
        let phi = self.s.m.phi(join, i1);
        self.s.m.set_phi(phi, into);
        let flag = self.s.m.cast(join, Cast::ZExt, phi, i32t);
        self.write_placed(inst, s.proceed(), flag, None);
        Ok(())
    }
}

impl Shader {
    /// The field registers' values from the query's getters (`committed`: the committed
    /// hit's, else the candidate's), in [`sites::Field::slot`] order, in block `c`.
    fn query_fields(&mut self, c: usize, rq: V, committed: bool) -> Vec<V> {
        let i32t = self.t.i32;
        // (Candidate / Committed InstanceID, InstanceContributionToHitGroupIndex,
        // InstanceIndex, GeometryIndex, PrimitiveIndex)
        let ops: [(u32, u32); 5] = [(202, 208), (214, 215), (201, 207), (203, 209), (204, 210)];
        let mut out = Vec::with_capacity(ops.len());
        for (slot, &(candidate, commit)) in ops.iter().enumerate() {
            let op = if committed { commit } else { candidate };
            let mut v = self.op(c, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, op, &[rq]);
            if slot == 3 {
                // (the geometry's word holds its index from bit 8)
                let eight = self.m.i32(8);
                v = self.m.bin(c, Bin::Shl, v, eight);
            }
            out.push(v);
        }
        out
    }

    /// The triangle's barycentrics (`committed`: the committed hit's), in block `c`.
    fn query_barycentrics(&mut self, c: usize, rq: V, committed: bool) -> [V; 2] {
        let f32t = self.t.f32;
        let op = if committed { 194 } else { 193 };
        let (i, j) = (self.m.i8(0), self.m.i8(1));
        let bi = self.op(c, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, op, &[rq, i]);
        let bj = self.op(c, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, op, &[rq, j]);
        [bi, bj]
    }

    /// Read the completed query only for traced lanes. DXR allows status
    /// and RayT on a miss, but the triangle and instance getters require a
    /// committed hit. Selecting their results after an invalid read is too late.
    pub(in crate::emit) fn committed_record(
        &mut self,
        entry: usize,
        run: V,
        rq: V,
        needs_bary: bool,
    ) -> (usize, Vec<V>) {
        let test = self.m.new_block();
        let read = self.m.new_block();
        let join = self.m.new_block();
        self.m.terminate(entry, Term::CondBr(run, test, join));
        let (i1, i32t, f32t) = (self.t.i1, self.t.i32, self.t.f32);
        let status = self.op(test, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 184, &[rq]);
        let one = self.m.i32(1); // COMMITTED_TRIANGLE_HIT
        let hit = self.m.cmp(test, pred::EQ, status, one);
        let t = self.op(test, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 200, &[rq]);
        self.m.terminate(test, Term::CondBr(hit, read, join));

        let front = self.op(read, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1, 192, &[rq]);
        let geometry = self.op(read, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, 209, &[rq]);
        let (fls, zero, no_t) = (self.m.bool(false), self.m.i32(0), self.m.f32(0));
        // Values on a triangle hit, on a traced miss and in an untraced lane.
        let mut values = vec![
            (hit, fls, fls), (t, t, no_t), (front, fls, fls), (geometry, zero, zero),
        ];
        if needs_bary {
            values.extend(self.query_barycentrics(read, rq, true).map(|v| (v, no_t, no_t)));
        }
        values.extend(self.query_fields(read, rq, true).into_iter().map(|v| (v, zero, zero)));
        self.m.terminate(read, Term::Br(join));

        // Untraced lanes and misses use the same defaults, except that a
        // traced miss keeps its RayT. The caller restores entry registers.
        let mut out = Vec::with_capacity(values.len());
        for (v, miss, default) in values {
            let phi = self.m.phi(join, self.m.type_of(v));
            self.m.set_phi(phi, vec![(v, read), (miss, test), (default, entry)]);
            out.push(phi);
        }
        (join, out)
    }
}

impl<'a> Lower<'a> {
    /// The hit kind of a triangle hit: 0xFE front face, 0xFF back face.
    fn hit_kind(&mut self, c: usize, front: V) -> V {
        let (f, k) = (self.s.m.i32(0xFE), self.s.m.i32(0xFF));
        self.s.m.select(c, front, f, k)
    }

    /// At P', under the guard: the candidate registers and the candidate's field registers.
    fn ray_candidate(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic, site: &sites::Site) -> Result<(), Why> {
        let body = site.body.as_ref().ok_or("a candidate at a site without a body")?;
        let (rq, _, _) = self.open_query(s)?;
        let (i1, f32t) = (self.s.t.i1, self.s.t.f32);
        let guard = self.guard(b, i)?;
        let gate = self.begin_guarded(guard);
        let c = self.cur;
        let zero = self.s.m.i32(0);
        let t = self.s.op(c, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, 199, &[rq]);
        let front = self.s.op(c, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1, 191, &[rq]);
        let bary = body
            .candidates
            .iter()
            .any(|o| matches!(o.1, Meaning::BaryI | Meaning::BaryJ))
            .then(|| self.s.query_barycentrics(c, rq, false));
        let mut regs = Vec::new();
        let mut values = Vec::new();
        for &(reg, meaning) in body.candidates {
            let v = match meaning {
                Meaning::T => self.as_int(t),
                Meaning::HitKind => self.hit_kind(c, front),
                Meaning::Hit | Meaning::Instance => self.s.m.i32(1),
                Meaning::BaryI | Meaning::BaryJ => {
                    let [bi, bj] = bary.ok_or("barycentrics not read")?;
                    self.as_int(if meaning == Meaning::BaryI { bi } else { bj })
                }
                Meaning::Zero => zero,
                Meaning::CommittedTOrEntry => return Err("a candidate register the query cannot give"),
            };
            regs.push(Reg::V(reg));
            values.push((v, zero));
        }
        for (reg, v) in s.candidate_fields().into_iter().zip(self.s.query_fields(c, rq, false)) {
            regs.push(reg);
            values.push((v, zero));
        }
        let out = self.end_guarded(gate, &values);
        for (reg, v) in regs.into_iter().zip(out) {
            self.write_placed(inst, reg, v, guard);
        }
        Ok(())
    }

    /// At J: `CommitNonOpaqueTriangleHit` where the decision register holds the commit
    /// value, under J's guard; diagnostics builds count the commits.
    fn ray_commit(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic, site: &sites::Site) -> Result<(), Why> {
        let body = site.body.as_ref().ok_or("a commit at a site without a body")?;
        let (rq, _, _) = self.open_query(s)?;
        let void = self.s.t.void;
        let guard = self.guard(b, i)?;
        let d = inst.read(Reg::V(body.decision)).ok_or("an unread decision register")?;
        let d = self.i32_of(d)?;
        let c = self.cur;
        let (p, value) = match body.commit {
            sites::Commit::Eq(k) => (pred::EQ, k),
            sites::Commit::Ne(k) => (pred::NE, k),
        };
        let want = self.s.m.i32(value);
        let yes = self.s.m.cmp(c, p, d, want);
        let yes = match guard {
            Some(g) => self.s.m.bin(c, Bin::And, g, yes),
            None => yes,
        };
        let (commit, join) = (self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(yes, commit, join));
        self.s.op(commit, "rayQuery_CommitNonOpaqueTriangleHit", Attr::NoUnwind, void, 182, &[rq]);
        if sites::counted() {
            self.body_count(commit, s, 2);
        }
        self.s.m.terminate(commit, Term::Br(join));
        self.cur = join;
        Ok(())
    }

    /// At X', under the guard: the outputs and the committed field registers from the
    /// committed hit, in lanes that traced; a miss elsewhere. Diagnostics builds count the
    /// hits and keep samples of them.
    fn ray_committed(&mut self, inst: &Inst, b: usize, i: usize, s: Synthetic, site: &sites::Site) -> Result<(), Why> {
        let (rq, traced, ray) = self.open_query(s)?;
        let i32t = self.s.t.i32;
        let guard = self.guard(b, i)?;
        let c = self.cur;
        let run = match guard {
            Some(g) => self.s.m.bin(c, Bin::And, g, traced),
            None => traced,
        };
        let needs_bary = site.outputs.iter().any(|o| matches!(o.1, Meaning::BaryI | Meaning::BaryJ));
        let (j, out) = self.s.committed_record(c, run, rq, needs_bary);
        self.cur = j;
        let (one, zero) = (self.s.m.i32(1), self.s.m.i32(0));
        let (hit, t, front, geometry) = (out[0], self.as_int(out[1]), out[2], out[3]);
        let bary: Vec<V> = out[4..4 + 2 * usize::from(needs_bary)].iter().map(|&v| self.as_int(v)).collect();
        let fields = &out[4 + 2 * usize::from(needs_bary)..];
        let kind = self.hit_kind(j, front);
        let (mut regs, mut vals) = (Vec::new(), Vec::new());
        for &(reg, meaning) in site.outputs {
            let at_e = |l: &mut Self| -> Result<V, Why> {
                let v = inst.read(Reg::V(reg)).ok_or("an unread output register")?;
                l.i32_of(v)
            };
            let v = match meaning {
                Meaning::Hit | Meaning::Instance => self.s.m.select(j, hit, one, zero),
                Meaning::Zero => zero,
                Meaning::CommittedTOrEntry => {
                    let e = at_e(self)?;
                    self.s.m.select(j, hit, t, e)
                }
                Meaning::HitKind => {
                    let e = at_e(self)?;
                    self.s.m.select(j, hit, kind, e)
                }
                Meaning::BaryI | Meaning::BaryJ => {
                    let e = at_e(self)?;
                    let v = bary[usize::from(meaning == Meaning::BaryJ)];
                    self.s.m.select(j, hit, v, e)
                }
                Meaning::T => return Err("an output the committed hit cannot give"),
            };
            regs.push(Reg::V(reg));
            vals.push(v);
        }
        regs.extend(s.committed_fields());
        vals.extend(fields.iter().copied());
        if sites::counted() {
            let (count, after) = (self.s.m.new_block(), self.s.m.new_block());
            self.s.m.terminate(j, Term::CondBr(hit, count, after));
            self.body_count(count, s, 3);
            self.s.m.terminate(count, Term::Br(after));
            self.cur = after;
            if s.site < SAMPLE_SITES {
                let front = self.s.m.cast(after, Cast::ZExt, front, i32t);
                let [index, id, primitive] = [fields[2], fields[0], fields[4]];
                let none = self.s.m.i32(0);
                let record: Vec<V> =
                    ray.iter().copied().chain([t, index, id, geometry, primitive, front, none, none]).collect();
                self.body_sample(s, hit, &record);
            }
        }
        for (reg, v) in regs.into_iter().zip(vals) {
            self.write_placed(inst, reg, v, guard);
        }
        Ok(())
    }

    /// Adds 1 to cell `cell` of site `s`'s counts, in block `block`.
    fn body_count(&mut self, block: usize, s: Synthetic, cell: u32) {
        let i32t = self.s.t.i32;
        let h = self.s.root_uav_handle(SLOT_RT_COUNTS);
        let (zero, one) = (self.s.m.i32(0), self.s.m.i32(1));
        let byte = self.s.m.i32((s.site * 4 + cell) * 4);
        let iu = self.s.m.undef(i32t);
        self.s.op(block, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[h, zero, byte, iu, iu, one]);
    }

    /// A site with a candidate body, at X': where it hit, the lane's sample ([`SAMPLES_AT`])
    /// if it is among the first: `record` (the ray, the committed hit's t, instance index,
    /// instance ID, geometry, primitive and front face, two dwords 0).
    fn body_sample(&mut self, s: Synthetic, hit: V, record: &[V]) {
        let (i32t, void) = (self.s.t.i32, self.s.t.void);
        let c = self.cur;
        let area = SAMPLES_AT + s.site * SITE_SAMPLES;
        let (take, store, join) = (self.s.m.new_block(), self.s.m.new_block(), self.s.m.new_block());
        self.s.m.terminate(c, Term::CondBr(hit, take, join));
        let h = self.s.root_uav_handle(SLOT_RT_COUNTS);
        let (iu, zero, one, four) = (self.s.m.undef(i32t), self.s.m.i32(0), self.s.m.i32(1), self.s.m.i32(4));
        let counter = self.s.m.i32(area * 4);
        let n = self.s.op(take, "atomicBinOp.i32", Attr::NoUnwind, i32t, 78, &[h, zero, counter, iu, iu, one]);
        let limit = self.s.m.i32(SAMPLES_KEPT);
        let room = self.s.m.cmp(take, pred::IULT, n, limit);
        self.s.m.terminate(take, Term::CondBr(room, store, join));
        let stride = self.s.m.i32(SAMPLE_DWORDS);
        let first = self.s.m.i32(area + 1);
        let at = self.s.m.bin(store, Bin::Mul, n, stride);
        let at = self.s.m.bin(store, Bin::Add, first, at);
        let at = self.s.m.bin(store, Bin::Mul, at, four);
        let (mask, align) = (self.s.m.i8(0xF), self.s.m.i32(4));
        for (q, quad) in record.chunks(4).enumerate() {
            let off = self.s.m.i32(16 * q as u32);
            let byte = self.s.m.bin(store, Bin::Add, at, off);
            let mut args = vec![h, byte, iu];
            args.extend(quad);
            args.extend([mask, align]);
            self.s.op(store, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &args);
        }
        self.s.m.terminate(store, Term::Br(join));
        self.cur = join;
    }
}

#[cfg(test)]
mod miss_tests {
    use super::*;
    use crate::emit::{self, HostShader, lower, shader};
    use crate::native::{ComputeIo, HwStage, NativeProgram, RootParam, StageIo};
    use crate::{Container, FourCC, io, ir, resource, structure};

    fn compute(words: &[u32]) -> NativeProgram {
        NativeProgram {
            stage: HwStage::Cs, wave64: false, vgprs: 128,
            layout: vec![], used: vec![],
            io: StageIo::Cs(ComputeIo { rsrc2: 0, threads: [32, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        }
    }

    fn translated(native: &NativeProgram, p: &ir::Program) -> (HostShader, Vec<String>) {
        let c = Container { digest: [0; 16], version: (0, 0), size: 0, parts: vec![], raw: &[] };
        let st = structure::structure(p).unwrap();
        let res = resource::track(p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(p, native).unwrap();
        shader::recording(|| emit::emit(&c, native, p, &st, &io, &res).unwrap())
    }

    fn check_miss(shader: &HostShader, ops: &[String]) {
        assert!(!ops.iter().any(|op| op.to_ascii_lowercase().contains("rayquery")), "{ops:?}");
        assert!(!shader.root_srvs.iter().any(|&slot| sites::is_rtas_slot(slot)));
        assert!(!shader.root_uavs.contains(&SLOT_RT_COUNTS));
        assert!(!shader.user_data.iter().any(|u| {
            matches!(u.root, RootType::Other(k) if (USER_RTAS..USER_RTAS + u32::from(RTAS_VIEWS)).contains(&k))
        }));
        let dxil = Container::parse(&shader.dxil).unwrap();
        let features = dxil.part(FourCC::SFI0).unwrap().data;
        assert_eq!(u64::from_le_bytes(features.try_into().unwrap()) & 0x10_0000, 0);
    }

    #[test]
    fn only_the_normal_query_emits_rt_calls_and_bindings() {
        // A table in s0, s1 = 0, s_load_dwordx4 s[8:11], s[0:1], 0.
        let mut native = compute(&[0xbe81_0380, 0x3d << 26 | 2 << 18 | 8 << 6, 125 << 25, 0xbf81_0000]);
        native.layout.push(RootParam {
            root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 0, slot: 0,
        });
        native.io = StageIo::Cs(ComputeIo { rsrc2: 1 << 1, threads: [32, 1, 1] });
        let p = ir::build(&native.code, false, native.vgprs).unwrap();
        let n = (0..sites::sites_listed() as u32).find(|&n| sites::site(n).unwrap().body.is_none()).unwrap();
        let site = sites::site(n).unwrap();
        let translate = || {
            let q = Synthetic { kind: Kind::Query, site: n, spare: 128, fields: 134 };
            let p = ir::rebuilt(&p, |blocks| {
                blocks[0].insts[1].machine.offset = site.view;
                blocks[0].insts.insert(2, q.inst(site.entry, false));
                Ok(())
            }).unwrap();
            translated(&native, &p)
        };
        let (normal, ops) = sites::with_test_miss(false, translate);
        assert!(ops.iter().any(|op| op == "allocateRayQuery"));
        assert!(normal.root_srvs.iter().any(|&slot| sites::is_rtas_slot(slot)));
        let (miss, ops) = sites::with_test_miss(true, translate);
        check_miss(&miss, &ops);
    }

    #[test]
    fn every_synthetic_step_has_defined_miss_values_without_a_query() {
        let native = compute(&[0xbf81_0000]);
        let p = ir::build(&native.code, false, native.vgprs).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();
        let parts = lower::Parts {
            native: &native, p: &p, st: &st, res: &res, io: &io,
            inputs: vec![], outputs: vec![], prims: vec![], mesh_stride: 0,
        };
        let shared = lower::Shared::of(&parts);
        let (bad, empty) = (Default::default(), Default::default());
        let mut l = Lower::new(&parts, &shared, &bad, &empty, &empty, &empty);
        l.unguarded = true;
        let before = l.s.m.inst_count();
        sites::with_test_miss(true, || {
            for n in 0..sites::sites_listed() as u32 {
                let site = sites::site(n).unwrap();
                for kind in [Kind::Query, Kind::Init, Kind::Trace, Kind::Proceed, Kind::Candidate, Kind::Commit, Kind::Committed] {
                    if site.body.is_none() && kind != Kind::Query {
                        continue;
                    }
                    let s = Synthetic { kind, site: n, spare: 192, fields: 182 };
                    let mut inst = s.inst(site.entry, false);
                    l.vals.clear();
                    // Distinct non-zero entry bits, including NaN payloads.
                    for (k, (_, v)) in inst.reads.iter_mut().enumerate() {
                        *v = ir::Value(k as u32);
                        l.vals.insert(*v, lower::Val::I32(l.s.m.i32(0x7fc0_0001 + k as u32)));
                    }
                    for (k, (_, v)) in inst.writes.iter_mut().enumerate() {
                        *v = ir::Value(256 + k as u32);
                    }
                    l.synthetic(&inst, 0, 0, s).unwrap();
                    for &(reg, v) in &inst.writes {
                        let keep = matches!(kind, Kind::Query | Kind::Committed) && matches!(
                            site.meaning(reg),
                            Some(Meaning::CommittedTOrEntry | Meaning::HitKind | Meaning::BaryI | Meaning::BaryJ)
                        );
                        let expected = if keep { l.i32_of(inst.read(reg).unwrap()).unwrap() } else { l.s.m.i32(0) };
                        assert_eq!(l.i32_of(v).unwrap(), expected, "site {n} {kind:?} {reg:?}");
                    }
                }
            }
        });
        assert_eq!(l.s.m.inst_count(), before);
        assert!(l.ray_queries.is_empty());
        assert!(l.s.root_srvs.is_empty() && l.s.root_uavs.is_empty());
    }

    #[test]
    fn unsubstituted_bvh32_and_bvh64_need_no_node_memory_on_miss() {
        for op in [0x66, 0x67] {
            // Memory descriptor at s[8:11], barycentric return mode. The
            // pointer is v0, so its node kind varies across the wave.
            let native = compute(&[
                0xbe88_0380, 0xbe89_0380, 0xbe8a_0380, 0xbe8b_03ff, 0x8100_0000,
                0x3c << 26 | op << 18 | 1 << 15 | 0xf << 8 | 1, 2 << 16 | 12 << 8,
                0xbf81_0000,
            ]);
            let p = ir::build(&native.code, false, native.vgprs).unwrap();
            let (shader, ops) = sites::with_test_miss(true, || translated(&native, &p));
            check_miss(&shader, &ops);
            assert!(!shader.root_srvs.contains(&emit::SLOT_MEMORY));
            assert!(!shader.root_uavs.contains(&emit::SLOT_FAULTS));
            assert!(!ops.iter().any(|op| op.starts_with("rawBufferLoad")), "{ops:?}");
        }
    }
}
