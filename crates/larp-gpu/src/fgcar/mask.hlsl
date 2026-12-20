// Marks the player's car for FSR 3.1 frame generation (crates/larp-gpu/src/fgcar).
//
// The stencil marks every vehicle alike (0x42 body, 0x41 person, 0x40 other),
// so the car is the still body pixel nearest to where the chase camera holds
// it (Anchor); bodies at about its depth seed the mark, which then spreads
// over vehicle pixels until the depth jumps. Around the car's box the field
// also marks a fading zone where its shadow can fall.
//
// PASS 0 NEAREST, 1 MARK, 2 ROWS, 3 COLUMNS, 4 FIELD, 5 BOX, 6 UNDER, run as
// NEAREST, MARK, ROWS/COLUMNS, BOX, UNDER, FIELD.

Texture2D<uint2> Stencil : register(t0);
Texture2D<float2> Motion : register(t1);
Texture2D<float> Depth : register(t2);
Texture2D<uint> MarkBefore : register(t3);   // the previous frame's mark
RWTexture2D<uint> Mark : register(u0);       // this frame's mark, render size
RWTexture2D<float2> Field : register(u1);    // the distortion field, render size
RWTexture2D<uint> Nearest : register(u2);    // 1x1: the candidate nearest Anchor, packed, complemented
RWTexture2D<uint> Box : register(u3);        // 4x1: the mark's least x and y, most x and y

cbuffer Settings : register(b0)
{
    uint2 RenderSize;
    uint2 VectorsSize;    // the part of the motion vector texture in use
    float2 MotionScale;   // motion vectors to pixels of VectorsSize
    uint StencilBits;     // the stencil bits of anything a vehicle is made of
    uint SeedMask;        // (stencil & SeedMask) == SeedValue: a vehicle's body
    uint SeedValue;
    uint DepthInverted;   // 1: depth 1 is near
    uint BeforeValid;     // 0: no previous frame's mark (reset): the field's y is its x
    float Unit;           // the field's value for a marked pixel: under half a pixel
    float ZoneUnit;       // one pixel: the zone is 0.26 to 0.38 of it, for its weight
    uint ShadowZone;      // 1: mark the shadow's zone
    float Zoom;           // from the previous frame to this: the field of view's change (1 none)
}

// The zoom, 16 bits in the field's row 0 (x, highest first, 0 or Unit), for
// the patched passes; it covers 1 +- ZoomRange.
static const uint ZoomBits = 16;
static const float ZoomRange = 0.1f;

uint ZoomCode()
{
    return uint(clamp(round((Zoom - 1.0f) * (32768.0f / ZoomRange)) + 32768.0f, 1.0f, 65534.0f));
}

// How far the zoom moves a pixel still against the camera (the car), in render pixels.
float ZoomPx(int2 p)
{
    return length(float2(p) + 0.5f - 0.5f * float2(RenderSize)) * abs(1.0f - 1.0f / max(Zoom, 0.5f));
}

// The most a car pixel may move between real frames, in render pixels.
static const float StillPx = 4.0f;
// Where the chase camera holds the car, in fractions of the screen.
static const float2 Anchor = float2(0.5f, 0.75f);
// No seed further from Anchor than this, in fractions of the screen's height.
static const float AnchorReach = 0.15f;
// Seeds: candidates within this ratio of distance from the camera of the nearest to Anchor.
static const float SeedDepthRatio = 1.25f;
// Neighbours further apart in distance than this ratio are not joined.
static const float JumpRatio = 1.04f;
// The field reaches this far past the mark, in render pixels (bilinear
// lookups, anti-aliased outline).
static const int Dilate = 2;
// A strip under the body, which the stencil leaves out (underside, contact
// shadow): BelowShare of the height plus half the road's motion, at most
// MostBelowShare. Its weight falls from 1 at the body to 0, stored as 0.41 to
// 0.43 of a pixel, or 0.44 to 0.46 in x where it is also the shadow's zone.
static const float BelowShare = 0.025f;
static const float MostBelowShare = 0.12f;

float StripLevel(float weight, bool zone)
{
    return Unit * ((zone ? 0.44f : 0.41f) + 0.02f * saturate(weight)) / 0.49f;
}

// The strip also fades out sideways past the body, by this share of its depth.
static const float SideShare = 0.5f;
static const int SideLeastPx = 4;
static const int SideMostPx = 32;
// UNDER: with the road moving at least this fast (render pixels per real
// frame), what under the car moves at most this share of it moves with the car.
static const float UnderLeastRoadPx = 12.0f;
static const float UnderStillShare = 0.2f;

// A pixel's motion between real frames, in render pixels.
float MotionPx(int2 p)
{
    const float2 toVectors = float2(VectorsSize) / float2(RenderSize);
    const uint2 v = min(uint2((float2(p) + 0.5f) * toVectors), VectorsSize - 1);
    return length(Motion.Load(int3(v, 0)) * MotionScale / toVectors);
}

bool NoBox(uint4 box) { return box.x > box.z || box.y > box.w; }

// The road's motion just under the car, in render pixels: 0 without a box.
float RoadMotionPx(uint4 box)
{
    if (NoBox(box))
        return 0.0f;
    const int2 under = int2((box.x + box.z) / 2, min(box.w + uint(BelowShare * float(RenderSize.y)) + 2, RenderSize.y - 1));
    return MotionPx(under);
}

// How far below the body the strip reaches, in render pixels.
int BelowPx(uint4 box)
{
    const float height = float(RenderSize.y);
    return int(min(BelowShare * height + 0.5f * RoadMotionPx(box), MostBelowShare * height) + 0.5f);
}

uint4 LoadBox() { return uint4(Box[uint2(0, 0)], Box[uint2(1, 0)], Box[uint2(2, 0)], Box[uint2(3, 0)]); }
// The shadow's zone: the car's box grown by these shares of its width to the
// sides, and of its height above and below.
static const float ZoneSides = 0.8f;
static const float ZoneAbove = 0.3f;
static const float ZoneBelow = 1.0f;

uint StencilAt(int2 p) { return Stencil.Load(int3(p, 0)).g; }
bool Vehicle(int2 p) { return (StencilAt(p) & StencilBits) != 0; }
bool Body(int2 p) { return (StencilAt(p) & SeedMask) == SeedValue; }

// Proportional to 1 / distance with either depth direction: only ratios are used.
float Nearness(int2 p)
{
    const float z = Depth.Load(int3(p, 0));
    return max(DepthInverted != 0 ? z : 1.0f - z, 1e-12f);
}

bool Joined(float a, float b) { return max(a, b) <= min(a, b) * JumpRatio; }

bool Still(int2 p) { return MotionPx(p) <= StillPx + ZoomPx(p); }

float FromAnchor(uint2 p) { return length(float2(p) + 0.5f - Anchor * float2(RenderSize)); }

// How far off this frame's box the previous frame's mark is looked for, in render pixels.
static const int Slack = 8;

#if PASS == 4
// Exactly the nearest hits searched by StripWeight, for all 8 rows
// of the tile. Pack current/previous distances. No global scratch UAV.
groupshared uint Columns[8*72];

void BuildColumns(int2 tile, uint t, int below, int side, uint4 box)
{
    if (NoBox(box) || tile.y+7 <= int(box.y) || tile.y > int(box.w)+below+Slack
        || tile.x+7 < int(box.x)-side-Slack || tile.x > int(box.z)+side+Slack)
        return;
    for (int col=int(t); col<8+2*side; col+=64)
    {
        int x = tile.x + col - side;
        if (x < 0 || x >= int(RenderSize.x)) continue;
        int now = -65535, last = -65535;
        // Find row zero's two nearest hits first. Interior tiles usually
        // find both on the first tap. Slide the two hit positions through
        // the next seven rows with exactly one new texel per column.
        int top = tile.y-Dilate-1;
        [loop]
        for (int y=top; y>=tile.y-below; --y) {
            int2 q = int2(x, clamp(y,0,int(RenderSize.y)-1));
            if (now == -65535 && Mark[q]!=0) now=y;
            if (BeforeValid!=0 && last == -65535 && MarkBefore.Load(int3(q,0))!=0) last=y;
            if (now != -65535 && (BeforeValid==0 || last != -65535)) break;
        }
        [unroll]
        for (int local=0; local<8; ++local) {
            if (local>0) {
                int y = top+local;
                int2 q = int2(x, clamp(y,0,int(RenderSize.y)-1));
                if (Mark[q]!=0) now=y;
                if (BeforeValid!=0 && MarkBefore.Load(int3(q,0))!=0) last=y;
            }
            int row = tile.y+local;
            uint a = row-now<=below ? uint(row-now) : 0u;
            uint b = row-last<=below ? uint(row-last) : 0u;
            Columns[local*72+col] = a | (b<<16);
        }
    }
}

float2 StripWeights(int2 p, uint4 box, int below, int side)
{
    const float span = float(max(below - Dilate, 1));
    const int step = max(1, side / 8);
    const int least = max(0, int(box.x) - Dilate - Slack);
    const int most = min(int(RenderSize.x)-1,int(box.z) + Dilate + Slack);
    const int taps = side / step;
    const int mid = (p.y&7)*72 + (p.x&7) + side;
    float2 best = 0.0f;
    // The result is a maximum of independent column weights.
    for (int j = -taps; j <= taps; ++j)
    {
        int k = j * step;
        if (p.x+k < least || p.x+k > most) continue;
        uint pair = Columns[mid+k];
        const float across = 1.0f - float(abs(k)) / float(side + 1);
        int2 up = int2(pair&65535u, pair>>16);
        float2 w = (1.0f - float2(up - Dilate - 1) / span) * across;
        best = max(best, float2(up.x>0 ? w.x : 0, up.y>0 ? w.y : 0));
    }
    return best;
}
#endif

bool Candidate(uint2 p)
{
    return FromAnchor(p) <= AnchorReach * float(RenderSize.y) && Body(int2(p)) && Still(int2(p));
}

// Distance from Anchor in the high 12 bits, nearness in the low 20.
uint Pack(uint2 p)
{
    const uint distance = min(uint(round(FromAnchor(p))), 4095u);
    return (distance << 20) | (asuint(Nearness(int2(p))) >> 11);
}

float PackedNearness(uint packed) { return asfloat((packed & 0xfffffu) << 11); }

// Marks only grow. Once a row has been closed over contiguous runs,
// another spread cannot change it until a column adds a pixel (and
// vice versa). Separate cells for opposite axes, ordered by the UAV
// barrier already present between dispatches. Cell (0,0) is the seed.
uint2 RowFlag(uint y) { return uint2(1u+(y&63u), y>>6u); }
uint2 ColFlag(uint x) { return uint2(1u+(x&63u), 64u+(x>>6u)); }

#if PASS == 0

groupshared uint GroupNearest;

[numthreads(8, 8, 1)]
void main(uint2 p : SV_DispatchThreadID, uint t : SV_GroupIndex, uint2 groupId : SV_GroupID)
{
    if (t == 0)
        GroupNearest = 0;
    // The next BOX starts from none.
    if (all(p == 0))
    {
        Box[uint2(0, 0)] = 0xffffffffu;
        Box[uint2(1, 0)] = 0xffffffffu;
        Box[uint2(2, 0)] = 0u;
        Box[uint2(3, 0)] = 0u;
    }
    if (p.y==0u && p.x<RenderSize.x) Nearest[ColFlag(p.x)] = 0u;
    if (p.x==0u && p.y<RenderSize.y) Nearest[RowFlag(p.y)] = 0u;
    // Uniform tile rejection. The origin group still resets the box.
    float2 tileCenter = float2(groupId*8u) + 4.0f;
    float2 closest = max(0.0f,abs(tileCenter-Anchor*float2(RenderSize))-4.0f);
    if (max(closest.x,closest.y) > AnchorReach * float(RenderSize.y)+1.0f) return;
    GroupMemoryBarrierWithGroupSync();
    if (all(p < RenderSize) && Candidate(p))
    {
        uint ignored;
        InterlockedMax(GroupNearest, ~Pack(p), ignored);
    }
    GroupMemoryBarrierWithGroupSync();
    if (t == 0 && GroupNearest != 0)
    {
        uint ignored;
        InterlockedMax(Nearest[uint2(0, 0)], GroupNearest, ignored);
    }
}

#elif PASS == 1

[numthreads(8, 8, 1)]
void main(uint2 p : SV_DispatchThreadID)
{
    if (any(p >= RenderSize))
        return;
    const uint nearest = Nearest[uint2(0, 0)];
    [branch] if (nearest == 0) { Mark[p] = 0u; return; }
    bool seed = false;
    if (nearest != 0 && Candidate(p))
    {
        const float a = Nearness(int2(p));
        const float b = PackedNearness(~nearest);
        seed = max(a, b) <= min(a, b) * SeedDepthRatio;
    }
    Mark[p] = seed ? 1u : 0u;
    if (seed) {
        uint ignored;
        InterlockedOr(Nearest[RowFlag(p.y)],1u,ignored);
        InterlockedOr(Nearest[ColFlag(p.x)],1u,ignored);
    }
}

#elif PASS == 2 || PASS == 3

// One line per group, 4 pixels a thread. A run's start is the prefix maximum
// of run starts; a marked pixel flags its run, and the whole run is marked.
#ifndef MASK_THREADS
#define MASK_THREADS 1024
#endif
static const uint LineThreads = MASK_THREADS;
groupshared uint ActiveLine;
static const uint PerThread = 4;
// Read from one bank and publish into the other. Four-way prefix
// maximum works for partial lengths and does not assume a wave size.
groupshared int Carry[2 * LineThreads];
groupshared uint Runs[LineThreads * PerThread / 32];

int2 LinePixel(uint lineIndex, uint i)
{
#if PASS == 2
    return int2(i, lineIndex);
#else
    return int2(lineIndex, i);
#endif
}

[numthreads(MASK_THREADS, 1, 1)]
void main(uint3 group : SV_GroupID, uint t : SV_GroupIndex)
{
    const uint lineIndex = group.x;
#if PASS == 2
    const uint length = min(RenderSize.x, LineThreads * PerThread);
#else
    const uint length = min(RenderSize.y, LineThreads * PerThread);
#endif
    int start[PerThread];
    bool vehicle[PerThread];
    int run = -1;
    const uint first = t * PerThread;
    // A row/column without any input marks cannot propagate one.
    // The test is uniform over this line. All lanes finish reading
    // the old marks before any mark is written.
    if (t == 0) {
#if PASS == 2
        uint2 own = RowFlag(lineIndex);
#else
        uint2 own = ColFlag(lineIndex);
#endif
        ActiveLine = Nearest[own];
        Nearest[own] = 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    if (ActiveLine == 0u) return;
    uint marks = 0;
    [unroll]
    for (uint z = 0; z < PerThread; ++z) {
        uint j = first + z;
        if (j < length && Mark[LinePixel(lineIndex, j)] != 0) marks |= 1u << z;
    }
    // Carry synchronization below completes the mark reads in every lane.
    bool before = first > 0 && first - 1 < length && Vehicle(LinePixel(lineIndex, first - 1));
    float beforeNear = before ? Nearness(LinePixel(lineIndex, first - 1)) : 0.0f;
    [unroll]
    for (uint k = 0; k < PerThread; ++k)
    {
        const uint i = first + k;
        vehicle[k] = i < length && Vehicle(LinePixel(lineIndex, i));
        const float near = vehicle[k] ? Nearness(LinePixel(lineIndex, i)) : 0.0f;
        if (vehicle[k] && (!before || !Joined(near, beforeNear)))
            run = int(i);
        start[k] = run;
        before = vehicle[k];
        beforeNear = near;
    }
    if (t < LineThreads * PerThread / 32)
        Runs[t] = 0;
    Carry[t] = run;
    GroupMemoryBarrierWithGroupSync();
    uint bank = 0;
    [unroll]
    for (uint offset = 1; offset < LineThreads; offset <<= 2)
    {
        // Saturating the lane at zero simply repeats the first valid
        // prefix, which cannot change max(). No speculative OOB reads.
        uint i1 = t - min(t, offset);
        uint i2 = t - min(t, 2 * offset);
        uint i3 = t - min(t, 3 * offset);
        int prefix = max(max(Carry[bank+t], Carry[bank+i1]),
                         max(Carry[bank+i2], Carry[bank+i3]));
        bank = LineThreads - bank;
        Carry[bank+t] = prefix;
        GroupMemoryBarrierWithGroupSync();
    }
    const int carried = t > 0 ? Carry[bank+t-1] : -1;
    [unroll]
    for (uint m = 0; m < PerThread; ++m)
    {
        start[m] = max(start[m], carried);
        if (vehicle[m] && (marks & (1u << m)) != 0)
        {
            uint ignored;
            InterlockedOr(Runs[uint(start[m]) >> 5], 1u << (uint(start[m]) & 31), ignored);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    [unroll]
    for (uint n = 0; n < PerThread; ++n)
    {
        if (vehicle[n] && (marks & (1u << n)) == 0u &&
            ((Runs[uint(max(0,start[n])) >> 5] >> (uint(start[n]) & 31)) & 1) != 0) {
            Mark[LinePixel(lineIndex, first + n)] = 1u;
            uint ignored;
#if PASS == 2
            InterlockedOr(Nearest[ColFlag(first+n)],1u,ignored);
#else
            InterlockedOr(Nearest[RowFlag(first+n)],1u,ignored);
#endif
        }
    }
}

#elif PASS == 4

// Cache the 5x5 dilations for both frames in a single tile with a
// two-pixel halo. All lanes, including the last partial tile, cooperate.
groupshared uint Cover[144];
[numthreads(8, 8, 1)]
void main(uint2 p : SV_DispatchThreadID, uint t : SV_GroupIndex, uint2 tid : SV_GroupThreadID)
{
    // The next frame's NEAREST starts from none.
    if (all(p == 0))
        Nearest[uint2(0, 0)] = 0;
    const int2 origin = int2(p-tid) - Dilate;
    [unroll]
    for (uint slot = t; slot < 144; slot += 64) {
        int2 q = clamp(origin + int2(slot % 12, slot / 12), int2(0,0), int2(RenderSize)-1);
        Cover[slot] = (Mark[q]!=0 ? 1u : 0u) |
            ((BeforeValid!=0 && MarkBefore.Load(int3(q,0))!=0) ? 2u : 0u);
    }
    const uint4 box = LoadBox();
    const int below = BelowPx(box);
    const int side = clamp(int(SideShare * float(below)), SideLeastPx, SideMostPx);
    if (below > Dilate)
        BuildColumns(int2(p-tid), t, below, side, box);
    GroupMemoryBarrierWithGroupSync();
    if (any(p >= RenderSize)) return;
    uint hits = 0;
    [unroll] for (uint y=0; y<5; ++y)
        [unroll] for (uint x=0; x<5; ++x)
            hits |= Cover[(tid.y+y)*12 + tid.x+x];
    bool now = (hits & 1u)!=0;
    bool before = (hits & 2u)!=0;
    const bool body = now;
    const bool bodyBefore = before;
    float weightNow = 0.0f;
    float weightBefore = 0.0f;
    // Near the box only (the previous frame's mark may lie a little off it).
    if (!NoBox(box) && int(p.y) > int(box.y) && int(p.y) <= int(box.w) + below + Slack
        && int(p.x) >= int(box.x) - side - Slack && int(p.x) <= int(box.z) + side + Slack)
    {
        if (below > Dilate && (!body || (!bodyBefore && BeforeValid != 0))) {
            float2 result = StripWeights(int2(p), box, below, side);
            if (!body) weightNow = result.x;
            if (!bodyBefore && BeforeValid!=0) weightBefore = result.y;
        }
    }
    now = body || weightNow > 0.0f;
    before = bodyBefore || weightBefore > 0.0f;
    float zone = 0.0f;
    if (!now && ShadowZone != 0)
    {
        if (box.x <= box.z && box.y <= box.w)
        {
            const float2 size = float2(box.zw - box.xy) + 1.0f;
            const float2 at = float2(p) + 0.5f;
            // How far past the box, as a share of the growth on that side.
            const float2 lead = max(float2(box.xy) - at, 0.0f) / (size * float2(ZoneSides, ZoneAbove));
            const float2 trail = max(at - (float2(box.zw) + 1.0f), 0.0f) / (size * float2(ZoneSides, ZoneBelow));
            const float past = max(max(lead.x, lead.y), max(trail.x, trail.y));
            zone = saturate(2.0f * (1.0f - past));
            // Not over traffic, which moves on its own.
            if (zone > 0.0f && Vehicle(int2(p)))
                zone = 0.0f;
        }
    }
    float2 field;
    field.x = body ? Unit : (now ? StripLevel(weightNow, ShadowZone != 0) : (zone > 0.0f ? ZoneUnit * (0.26f + 0.12f * zone) : 0.0f));
    if (BeforeValid == 0)
        field.y = body || now ? (body ? Unit : StripLevel(weightNow, false)) : 0.0f;
    else
        field.y = bodyBefore ? Unit : (before ? StripLevel(weightBefore, false) : 0.0f);
    if (p.y == 0 && p.x < ZoomBits)
        field = float2(((ZoomCode() >> (ZoomBits - 1 - p.x)) & 1u) != 0 ? Unit : 0.0f, 0.0f);
    Field[p] = field;
}

#elif PASS == 5

// One shared OR packs the occupied rows and columns. A tile is 8x8.
// Only the lane publishing the four global extrema needs bit scans.
groupshared uint Occupied;
[numthreads(8, 8, 1)]
void main(uint2 p : SV_DispatchThreadID, uint t : SV_GroupIndex, uint2 tid : SV_GroupThreadID)
{
    if (t == 0) Occupied = 0u;
    GroupMemoryBarrierWithGroupSync();
    if (all(p < RenderSize) && Mark[p] != 0)
    {
        uint ignored;
        InterlockedOr(Occupied, (1u << tid.x) | (256u << tid.y), ignored);
    }
    GroupMemoryBarrierWithGroupSync();
    if (t == 0 && Occupied != 0u)
    {
        uint cols = Occupied & 255u;
        uint rows = Occupied >> 8u;
        uint ignored;
        InterlockedMin(Box[uint2(0, 0)], p.x + firstbitlow(cols), ignored);
        InterlockedMin(Box[uint2(1, 0)], p.y + firstbitlow(rows), ignored);
        InterlockedMax(Box[uint2(2, 0)], p.x + firstbithigh(cols), ignored);
        InterlockedMax(Box[uint2(3, 0)], p.y + firstbithigh(rows), ignored);
    }
}

#elif PASS == 6

// Below the car's middle: vehicle pixels at the car's depth (exhaust, hitch),
// and at speed whatever stays with the car, join the mark.
[numthreads(8, 8, 1)]
void main(uint2 p : SV_DispatchThreadID)
{
    if (any(p >= RenderSize))
        return;
    const uint4 box = LoadBox();
    if (NoBox(box) || p.x < box.x || p.x > box.z || p.y < (box.y + box.w) / 2 || int(p.y) > int(box.w) + BelowPx(box))
        return;
    if (Mark[p] != 0)
        return;
    // Whatever its motion vectors say: the title may give them none.
    const uint nearest = Nearest[uint2(0, 0)];
    if (nearest != 0 && Vehicle(int2(p)))
    {
        const float a = Nearness(int2(p));
        const float b = PackedNearness(~nearest);
        if (max(a, b) <= min(a, b) * SeedDepthRatio)
        {
            Mark[p] = 1u;
            return;
        }
    }
    const float road = RoadMotionPx(box);
    if (road >= UnderLeastRoadPx && MotionPx(int2(p)) <= max(StillPx, UnderStillShare * road) + ZoomPx(int2(p)))
        Mark[p] = 1u;
}

#endif
