#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Generated frames of a drive seen from the driver's seat, and from behind the car: by day, under street lamps, slowly and in a
# bend, with a car ahead and one coming the other way, with lamps that glow, with the car's own shadow behind it, fast on an open road,
# where nothing hides the lane ahead, and with a car that comes the other way at the speed of ordinary traffic (in the others it is three times as fast).
# Requires macOS with Metal; no game. The CPU draws every picture, the one
# half way between two of them too, so what a generated frame should show is known exactly. The last four pictures count, in the fast
# drives all of those from one street lamp to the next: as the car passes one its own shadow swings around it.
# FG_SEAT_GLASS=1..9 and FG_SEAT_MIRROR=1..21 are separate tests with --drive 3 --view seat.
# Glass 8 ramps opacity along one windshield streak. A two-level
# change in the inputs and midpoint must not lose a whole color.
# Glass 9 paints an opaque stripe with plausible matching endpoint
# colors. The light behind it must remain completely hidden.
# FG_SEAT_RED=1 reruns the same checks for saturated red taillights.
# Modes 17..21 require FG_SEAT_RED=1 and byte equality. A broad panel,
# unrelated red/white lights, a dim prior companion, switching LEDs and
# distinct red/amber lights must not be treated as a moving taillight pair.
# Mirrors 1..4 move in either direction with and without cabin sway. 5..9 are
# stationary, blinking, repeated, alternating and far-depth controls.
# Modes 5..12 and 15..16 must remain byte-identical with tracking on and off.
# Mode 15 holds each pair of stationary indicators for two real frames.
# Mode 16 tests a switching indicator beside a one-row glint.
# 13 and 14 score full narrow lamps and their centers during fast motion.
# Usage: sh tools/macos/tests/fg-seat.sh [--bridge FILE] [--drive 0..10] [--view seat|chase] [--out FOLDER]
# Each drive runs with the values of v0.1.7 (VICTORY_FRAMEGEN_CABIN=0, _SHADE=1, _TRAFFIC=0, _LAMP=1: "before") and with those of R7 now
# (1, 2, 2 and 2: "now") on the same pictures. All twenty-two run one after the other unless
# --drive or --view picks some of them; they do not depend on each other and may run side by side.
# --bridge: the generator of another bridge of the same layout. One without the first of them is only measured, not judged.
# --out: pictures of the last pair (the older frame, the true middle, the generated ones) as PPM. Drawings, nothing of a game.
set -eu
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
src="$here/../metal-bridge.sh"
drives='0 1 2 3 4 5 6 7 8 9 10'
views='seat chase'
out=
usage() { echo 'usage: sh fg-seat.sh [--bridge FILE] [--drive 0..10] [--view seat|chase] [--out FOLDER]' >&2; exit 2; }
while [ "$#" -gt 0 ]; do
    [ "$#" -ge 2 ] || usage
    case "$1" in
        --bridge) [ -f "$2" ] || usage; src=$2 ;;
        --drive) case "$2" in [0-9]|10) drives=$2 ;; *) usage ;; esac ;;
        --view) case "$2" in seat|chase) views=$2 ;; *) usage ;; esac ;;
        --out) [ -d "$2" ] || usage; out=$2 ;;
        *) usage ;;
    esac
    shift 2
done
# (The layout the test was written for: a bridge with another one would be given wrong inputs. How far off the title draws the
# depth came last. A bridge from before that is compared all the same.)
layout_() { sed -n '/^struct fg_k {/{ s/ float jitter_b\[2\];//; p; }; /^#define FG_CUT_PCT /p' "$1"; }
[ "$(layout_ "$src")" = "$(layout_ "$here/../metal-bridge.sh")" ] || { echo 'FG layout mismatch' >&2; exit 2; }
grep -q 'CABIN_FG' "$src" && has=1 || has=0
if [ -n "${FG_SEAT_MIRROR:-}" ]; then
    grep -q '#if MIRROR_FG' "$src" && grep -q '@"MIRROR_FG": @(mirror_enabled)' "$here/fg-motion.sh" || { echo 'Mirror tracking unavailable' >&2; exit 2; }
fi
if [ "${FG_SEAT_GLASS:-}" = 5 ] || [ "${FG_SEAT_GLASS:-}" = 6 ] || [ "${FG_SEAT_GLASS:-}" = 7 ] || [ "${FG_SEAT_GLASS:-}" = 8 ] || [ "${FG_SEAT_GLASS:-}" = 9 ]; then
    grep -q '#if GLASS_FG' "$src" || { echo 'Glass tracking unavailable' >&2; exit 2; }
fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
{
    cat <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <math.h>
#include <stdlib.h>
#include <string.h>
OBJC
    printf '#define HAS_CABIN %s\n' "$has"
    sed -n '/^struct fg_k {/p; /^#define FG_CUT_PCT /p; /^static const char \*MVFG_SOURCE =/,/^    ".*";$/p' "$src"
    sed -n '/^static id<MTLTexture> texture(/,/^}/p' "$here/fg-motion.sh"
    sed -n '/^\/\/ A drive drawn by the CPU/,/^static BOOL drive(/p' "$here/fg-motion.sh" | sed '$d'
    cat <<'OBJC'
#define SL 0.7f             // half the picture's width at one metre
#define LAMP_EVERY 30.0f    // street lamps along the right side, their light eight metres up
#define LAMP_X 4.0f
#define LAMP_HIGH 8.0f
#define FAR_AWAY 9000.0f
enum { GLOW = 1, SUN = 2, OPEN = 4, CALM = 8 }; // lamps with a glow round them and a red pool behind the car; the sun ahead, so that the car's shadow lies behind it; the lane ahead is free; the other cars drive no faster than traffic does
static const struct drive { const char *what; float step, turn, x; int night, frames, extra; } drives[11] = {
    {"day, 2.0 m a frame", 2.0f, 0, 0, 0, 23}, {"night, 2.0 m a frame", 2.0f, 0, 0, 1, 23}, {"night, 0.5 m a frame", 0.5f, 0, 0, 1, 14}, {"night, a bend at 1.2 m", 1.2f, 0.5f, -3, 1, 32}, {"night, 0.8 m a frame", 0.8f, 0, 0, 1, 36},
    {"night, 2.0 m a frame, glowing lamps", 2.0f, 0, 0, 1, 23, GLOW}, {"day, 3.0 m a frame, the car's shadow behind it", 3.0f, 0, 0, 0, 20, SUN},
    {"day, 2.6 m a frame, an open road", 2.6f, 0, 0, 0, 22, SUN|OPEN}, {"night, 2.6 m a frame, an open road, glowing lamps", 2.6f, 0, 0, 1, 22, GLOW|OPEN},
    {"day, 2.6 m a frame, ordinary traffic", 2.6f, 0, 0, 0, 22, SUN|OPEN|CALM}, {"night, 2.0 m a frame, ordinary traffic, glowing lamps", 2.0f, 0, 0, 1, 23, GLOW|CALM} };
enum { SCORED = 4, BAND = 12 };
// How many of the last pictures count: where the car is fast all of those from one street lamp to the next, because its shadow swings around it as it passes one.
static int scored_(int d) { return drives[d].step < 2 ? SCORED : (int)ceilf(LAMP_EVERY/drives[d].step); }
struct pose { float x, z, yaw; };
static int mirror, red_lights;
struct moment { struct pose car[3]; float n; float wheel, sway[2]; BOOL night, seat; int extra; }; // car[0]: the camera's own
struct eye { float at[3], right[3], ahead[3], down[3], n; };
enum { SKY, ROAD_, STANDS, CABIN, OWN, AHEAD, ONCOMING, WHEEL };
struct hit { float c[3], z, lit; int id; };
static float ease_(float a, float b, float x) { const float t = fminf(fmaxf((x-a)/(b-a), 0), 1); return t*t*(3-2*t); }
static struct moment moment_of(int d, float n, BOOL seat) {
    const struct drive *v = &drives[d]; const float turn = v->turn*(float)M_PI/180, yaw = turn*n, last = v->frames - 1;
    struct moment m = { .n=n, .night = v->night, .seat = seat, .extra = v->extra };
    if (turn > 0) { const float r = v->step/turn; m.car[0] = (struct pose){ v->x + r*(1-cosf(yaw)), 40 + r*sinf(yaw), yaw }; }
    else m.car[0] = (struct pose){ v->x, 40 + v->step*n, 0 };
    m.car[1] = v->extra & OPEN ? (struct pose){ 4.6f, 40 + 16 + v->step*n + 0.25f*(last - n), 0 } : (struct pose){ 0.3f + 0.03f*n, 40 + 10 + v->step*n + 0.25f*(last - n), 0 }; // ahead, ever closer
    m.car[2] = (struct pose){ -3.7f, 40 + v->step*last + 9 + (v->extra & CALM ? 1.5f : v->step + 1.6f)*(last - n), (float)M_PI };  // meets the camera at the end
    m.wheel = 0.35f*sinf(0.35f*n);
    m.sway[0] = 0.0016f*sinf(1.7f*n); m.sway[1] = 0.0011f*sinf(2.3f*n + 1); // (the cabin moves by a pixel or two against the camera)
    if (mirror==1 || mirror==3 || mirror>=13) m.sway[0]=m.sway[1]=0;
    return m;
}
static struct eye eye_of(const struct moment *m) {
    const BOOL far = m->extra != 0; // (from further back the road behind the car can be seen)
    const float high = m->seat ? 1.15f : far ? 2.6f : 2.1f, low = m->seat ? 0.03f : far ? 0.15f : 0.0875f, back = m->seat ? 0 : far ? 8.6f : 5.6f, side = m->seat ? -0.36f : 0, cs = cosf(m->car[0].yaw), sn = sinf(m->car[0].yaw);
    return (struct eye){ { m->car[0].x - back*sn + side*cs, -high, m->car[0].z - back*cs - side*sn }, { cs, 0, -sn }, { sn, low, cs }, { -low*sn, 1, -low*cs }, 1 + low*low };
}
static float dot3(const float *a, const float *b) { return a[0]*b[0] + a[1]*b[1] + a[2]*b[2]; }
static BOOL project_(const struct eye *e, const float P[3], float *x, float *y) {
    const float q[3] = { P[0]-e->at[0], P[1]-e->at[1], P[2]-e->at[2] }, Z = dot3(q, e->ahead)/e->n;
    if (Z < 0.02f) return NO;
    *x = dot3(q, e->right)/(Z*SL); *y = dot3(q, e->down)/e->n/(Z*SL); return YES;
}
// A box that stands on the road: how far along the ray, which side of it (1, 2: its ends, 3: a side, 4: the top or bottom), where.
static float box(const float o[3], const float d[3], struct pose c, float wide, float high, float low, float half, int *face, float at[3]) {
    const float cs = cosf(c.yaw), sn = sinf(c.yaw), ox = o[0]-c.x, oz = o[2]-c.z;
    const float lo[3] = { ox*cs - oz*sn, o[1], ox*sn + oz*cs }, ld[3] = { d[0]*cs - d[2]*sn, d[1], d[0]*sn + d[2]*cs }, a[3][2] = { {-wide, wide}, {-high, -low}, {-half, half} };
    float near_ = -1e9f, far_ = 1e9f; int f = 0;
    for (int i = 0; i < 3; ++i) {
        const float q = fabsf(ld[i]) < 1e-9f ? 1e-9f : ld[i], t0 = (a[i][0]-lo[i])/q, t1 = (a[i][1]-lo[i])/q, tn = fminf(t0, t1);
        if (tn > near_) { near_ = tn; f = i == 0 ? 3 : i == 1 ? 4 : q > 0 ? 1 : 2; }
        far_ = fminf(far_, fmaxf(t0, t1));
    }
    if (near_ >= far_ || far_ <= 0) return 1e9f;
    if (face) { *face = f; for (int i = 0; i < 3; ++i) at[i] = lo[i] + near_*ld[i]; }
    return near_;
}
static float pool(float X, float Z, float k) {
    const float dx = X - LAMP_X, dz = Z - (LAMP_EVERY*k + 8), r2 = dx*dx + dz*dz, f = 1 + r2/90; return (1 - ease_(6.2f, 7.6f, sqrtf(r2)))/(f*f);
}
static float beam(float X, float Z, struct pose c, float s) {
    const float cs = cosf(c.yaw), sn = sinf(c.yaw), u = (X-c.x)*cs - (Z-c.z)*sn, w = (X-c.x)*sn + (Z-c.z)*cs - 2.1f, v = u/(1.1f + 0.17f*fmaxf(w, 0));
    return w <= 0 ? 0 : s*expf(-v*v)*ease_(0.5f, 4, w)/(1 + w*w/169);
}
static float light_on(const struct moment *m, float X, float Z) { // the road: lamps, in which cars throw shadows, and two cars' own beams
    if (!m->night) {
        if (m->extra & SUN) for (int i = 0; i < 3; ++i) { const float o[3] = { X, 0, Z }, to[3] = { 0.5f, -1, 0.9f }; if (hypotf(X-m->car[i].x, Z-m->car[i].z) < 6 && box(o, to, m->car[i], 0.92f, 1.35f, 0.2f, 2.1f, NULL, NULL) < 9) return 0.32f; }
        return 1;
    }
    float sum = 0.14f; const float k0 = roundf((Z-8)/LAMP_EVERY);
    for (int j = -1; j <= 1; ++j) {
        const float p = pool(X, Z, k0+j); if (p <= 0) continue;
        const float o[3] = { X, 0, Z }, to[3] = { LAMP_X-X, -LAMP_HIGH, LAMP_EVERY*(k0+j)+8-Z }; BOOL dark = NO;
        for (int i = 0; i < 3 && !dark; ++i) dark = hypotf(X-m->car[i].x, Z-m->car[i].z) < 5 && box(o, to, m->car[i], 0.92f, 1.35f, 0.2f, 2.1f, NULL, NULL) < 1;
        if (!dark) sum += 0.9f*p;
    }
    return sum + beam(X, Z, m->car[0], 0.6f) + beam(X, Z, m->car[2], 0.35f);
}
static float red_on(const struct moment *m, float X, float Z) { // what a car's tail lamps throw on the road behind it
    float sum = 0;
    for (int i = 0; i < 2; ++i) { const struct pose c = m->car[i]; const float cs = cosf(c.yaw), sn = sinf(c.yaw), u = (X-c.x)*cs - (Z-c.z)*sn, w = -2.1f - ((X-c.x)*sn + (Z-c.z)*cs); if (w > 0) sum += 0.8f*expf(-u*u/1.3f)*ease_(0, 0.35f, w)/(1 + w*w/1.6f); }
    return sum;
}
// The lamps' glow is drawn over everything, and nothing says so: depth and motion are those of what lies behind it.
static void glow(const struct moment *m, const struct eye *e, float x, float y, float c[3]) {
    for (int i = 0; i < 6; ++i) {
        const struct pose q = m->car[i/2]; const float cs = cosf(q.yaw), sn = sinf(q.yaw), lx = i & 1 ? 0.68f : -0.68f, lz = i < 4 ? -2.12f : 2.12f, P[3] = { q.x + lx*cs + lz*sn, -0.74f, q.z - lx*sn + lz*cs }; float a, b;
        if ((m->seat && i < 2) || !project_(e, P, &a, &b)) continue;
        const float Z = hypotf(P[0]-e->at[0], P[2]-e->at[2]), r = 0.17f/(Z*SL) + 0.006f, g = 0.55f*expf(-((x-a)*(x-a) + (y-b)*(y-b))/(r*r)), to[3] = { P[0]-e->at[0], P[1]-e->at[1], P[2]-e->at[2] };
        if (g < 0.002f || (!m->seat && i > 1 && box(e->at, to, m->car[0], 0.92f, 1.35f, 0.2f, 2.1f, NULL, NULL) < 1)) continue; // (hidden by the camera's own car)
        c[0] += g; c[1] += i < 4 ? 0.09f*g : 0.93f*g; c[2] += i < 4 ? 0.06f*g : 0.8f*g;
    }
}
// A vehicle approaches in the mirror. Its reflected light moves sideways
// even though the only depth and velocity available are the mirror's.
static int reflection(const struct moment *m, float x, float y, float *rgb) {
    if (!mirror) return 0;
    const float u=(x-.24f)*.5f*OW, v=(y+.43f)*.5f*OW;
    if (fabsf(u)>.165f*.5f*OW-6 || fabsf(v)>.05f*.5f*OW-6) return 0;
    const float r=mirror>=5 && mirror!=9 ? 2.0f : drives[3].frames-1-m->n, scale=180/(8+.25f*r);
    const float X=u/scale-(mirror==3 || mirror==4 ? -.4f : .4f)*(r-2), Y=1.15f-v/scale;
    const float a=fabsf(fabsf(X)-.62f)*scale, b=fabsf(Y-.6f)*scale;
    BOOL lamp=a<.23f*scale && b<.19f*scale;
    if (mirror==6 && ((int)m->n%2)) lamp=NO;
    if (mirror==8 || mirror>=10) lamp = fabsf(u-((int)m->n%2 ? 4.5f : -4.5f)) < 4.f && b<.19f*scale;
    // An unrelated stationary light and a matching pair on another surface.
    if (mirror==10 && fabsf(u-27)<7.f && b<.19f*scale) lamp=YES;
    if ((mirror==11 || mirror==12) && fabsf(u-27-((int)m->n%2 ? 4.5f : -4.5f))<4.f && b<.19f*scale) lamp=YES;
    // A-A-B and B-B-A switches evade the one-frame reversal check.
    if (mirror==15) {
        const float phase=((int)m->n/2)%2 ? 4.5f : -4.5f;
        lamp=fminf(fabsf(u-phase),fabsf(u-27.f-phase))<4.f && b<.19f*scale;
    }
    // Start dark so neither reversal nor repeated positions reject
    // the switch. A thin streak must not count as a second lamp.
    if (mirror==16) {
        const int phase=(int)m->n%3;
        const float offset=phase==1 ? -4.5f : 4.5f;
        lamp=phase && ((fabsf(u-offset)<4.f && b<.19f*scale) ||
                       (fabsf(u-27.f-offset)<4.f && b<.75f));
    }
    if (mirror>=17) {
        // The lamps line up in A and B. A four-step LED sequence holds
        // no reliable pair one step earlier. The fourth step is blank.
        const int phase=(int)m->n%4;
        const float d=u-10.f*(phase-1), x=fabsf(fabsf(d)-13.f);
        const float halfwidth=mirror==17 ? 11.f : 4.f;
        const BOOL on=phase!=3 && !(mirror==20 && phase==0);
        lamp=on && x<halfwidth && b<4.f;
        if (rgb) {
            rgb[0]=lamp ? 1.f : .09f; rgb[1]=lamp ? .10f : .09f; rgb[2]=lamp ? .065f : .1035f;
            if (lamp && d>0) {
                if (mirror==18) { rgb[1]=.94f; rgb[2]=.80f; }
                if (mirror==19 && phase==0) rgb[0]=.425f;
                if (mirror==21) rgb[1]=.49f;
            }
        }
        return lamp ? 1 : b<4.f && x<halfwidth+8.f ? 2 : 0;
    }
    // Continuous narrow reflections. In the overlap-free part, neither
    // unwarped endpoint is bright. Score the center separately as mode 14.
    if (mirror==13 || mirror==14) {
        const float mid = 10.0f*(m->n-drives[3].frames+3);
        const float dx = fabsf(fabsf(u-mid)-13.0f);
        lamp = dx<3.0f && b<4.0f;
        if (rgb) {
            rgb[0]=lamp?1.0f:.09f; rgb[1]=lamp?(red_lights?.10f:.94f):.09f; rgb[2]=lamp?(red_lights?.065f:.80f):.1035f;
        }
        if (lamp) return mirror==14 && dx>1.5f ? 0 : 1;
        return b<4.0f && dx>3.5f && dx<9.5f ? 2 : 0;
    }
    if (mirror==7) lamp = fabsf(remainderf(u,13.f))<4.f && b<.19f*scale;
    if (rgb) {
        const float k=(fabsf(X)<.95f && Y>=.16f && Y<1.08f) ? .14f :
            (fabsf(X)<.72f && Y>=1.08f && Y<1.38f) ? .07f : v>0 ? .09f : .035f;
        rgb[0]=lamp ? 1.0f : k; rgb[1]=lamp ? (red_lights ? .10f : .94f) : k; rgb[2]=lamp ? (red_lights ? .065f : .80f) : k*1.15f;
    }
    if (lamp) return 1;
    if (mirror==8 || mirror>=10) return b<.19f*scale && fabsf(u)<20 ? 2 : 0;
    if (mirror==7) return b<.19f*scale ? 2 : 0;
    return b<.19f*scale && a>.23f*scale+1 && a<.23f*scale+12 ? 2 : 0;
}
static BOOL cabin_at(const struct moment *m, float x, float y, struct hit *h) { // the driver's seat, over everything else
    x -= m->sway[0]; y -= m->sway[1];
    const float b = m->night ? 0.10f : 0.35f, rx = x + 0.30f, ry = y - 0.50f, rr = hypotf(rx, ry), a = atan2f(ry, rx) - m->wheel;
    h->id = WHEEL; h->z = 0.55f; h->lit = 0;
    if (rr < 0.26f) for (int j = 0; j < 3; ++j) { const float s = a - 2*(float)M_PI*j/3 - (float)M_PI/2; if (fabsf(sinf(s)*rr) < 0.02f && cosf(s) > 0) { h->c[0] = h->c[1] = 0.44f*b; h->c[2] = 0.46f*b; return YES; } }
    if (fabsf(rr - 0.27f) < 0.017f) { const float g = 0.286f*b*(fmodf(a*6/(float)M_PI + 24, 1) < 0.12f ? 1.5f : 1); h->c[0] = h->c[1] = h->c[2] = g; return YES; }
    h->id = CABIN;
    if (y > 0.245f + 0.05f*x*x - 0.045f*expf(-rx*rx/0.0289f)) { // the dashboard with its lit text
        h->z = 0.75f;
        if (fabsf(rx) < 0.11f && fabsf(y - 0.335f) < 0.03f && ((int)floorf((x+1)*110)*7 + (int)floorf(y*90)*3) % 5 < 2) { const float g = m->night ? 0.8f : 1; h->c[0] = 0.85f*g; h->c[1] = 0.95f*g; h->c[2] = g; return YES; }
        const float g = 0.32f*b*(fmodf(x*40 + y*13 + 80, 1) < 0.12f ? 1.6f : 1); h->c[0] = h->c[1] = h->c[2] = g; return YES;
    }
    const float g = b; h->c[0] = 0.5f*g; h->c[1] = 0.48f*g; h->c[2] = 0.46f*g;
    if (fabsf(x - 0.24f) < 0.165f && fabsf(y + 0.43f) < 0.05f) { h->z = mirror==9 ? 3.0f : mirror==11 && (x-.24f)*.5f*OW>13.f ? 0.40f : 0.55f; h->c[0] = 0.18f*g; reflection(m,x,y,h->c); return YES; }
    if (fabsf(x - 0.99f + (0.24f-y)*0.22f) < 0.045f) { h->z = 1.3f; return YES; }
    if (fabsf(x + 0.90f - (0.24f-y)*0.36f) < 0.07f) { h->z = 0.6f; return YES; }
    if (y < -0.505f + 0.02f*x*x) { h->z = 0.5f; return YES; }
    return NO;
}
static struct hit seen(const struct moment *m, const struct eye *e, float x, float y) {
    struct hit h; if (m->seat && cabin_at(m, x, y, &h)) return h;
    h = (struct hit){ { m->night ? 0.015f : 0.45f, m->night ? 0.02f : 0.60f, m->night ? 0.04f : 0.85f }, FAR_AWAY, 0, SKY };
    float d[3], best = 1e9f; for (int i = 0; i < 3; ++i) d[i] = e->right[i]*x*SL + e->ahead[i] + e->down[i]*y*SL;
    if (d[1] > 1e-3f && -e->at[1]/d[1] < 400) { // the road and the verge
        best = -e->at[1]/d[1]; const float X = e->at[0] + d[0]*best, Z = e->at[2] + d[2]*best, g = best < 60 ? 0.85f + 0.3f*grain(X, Z) : 1;
        float c[3] = { 0.34f*g, 0.33f*g, 0.32f*g };
        if (fabsf(X + 1.85f) < 0.08f) { c[0] = 0.85f; c[1] = 0.62f; c[2] = 0.12f; }
        else if (fabsf(X - 1.85f) < 0.07f && fmodf(Z, 9) < 3.5f) c[0] = c[1] = c[2] = 0.88f;
        if (fmodf(Z, 7.3f) < 0.22f) for (int i = 0; i < 3; ++i) c[i] *= 0.5f;
        if (fabsf(X) > 6.4f) { c[0] *= 0.6f; c[1] *= 0.8f; c[2] *= 0.5f; }
        h.lit = light_on(m, X, Z); h.id = ROAD_; for (int i = 0; i < 3; ++i) h.c[i] = c[i]*h.lit;
        if (m->extra & GLOW) { const float red = red_on(m, X, Z); h.c[0] += c[0]*red; h.c[1] += 0.10f*c[1]*red; h.c[2] += 0.07f*c[2]*red; }
    }
    for (int s = 0; s < 2; ++s) { // a guard rail on either side, a post every two metres
        const float sx = s ? -7.4f : 7.0f, t = (sx - e->at[0])/(fabsf(d[0]) < 1e-9f ? 1e-9f : d[0]), Y = e->at[1] + d[1]*t, Z = e->at[2] + d[2]*t;
        if (t <= 0.05f || t >= best || t >= 200) continue;
        const BOOL rail = Y < -0.42f && Y > -0.78f; if (!rail && !(Y < 0 && Y > -0.7f && fmodf(Z, 2) < 0.12f)) continue;
        const float l = m->night ? 0.12f + 0.8f*pool(sx*0.6f, Z, roundf((Z-8)/LAMP_EVERY)) : 1, g = l*(rail ? 0.55f + 0.2f*sinf((Y+0.6f)*26) : 0.2f);
        best = t; h.id = STANDS; h.lit = l; h.c[0] = h.c[1] = g; h.c[2] = 1.05f*g;
    }
    const float flat = d[0]*d[0] + d[2]*d[2], first = floorf((e->at[2]-8)/LAMP_EVERY) - 1;
    for (int k = 0; k < 7; ++k) { // the lamps
        const float az = LAMP_EVERY*(first+k) + 8 - e->at[2], ax = LAMP_X + 3.4f - e->at[0], t = (ax*d[0] + az*d[2])/flat, Y = e->at[1] + d[1]*t;
        if (t > 0.05f && t < best && fabsf(ax*d[2] - az*d[0])/sqrtf(flat) < 0.09f && Y < 0 && Y > -LAMP_HIGH) { best = t; h.id = STANDS; h.lit = 0; const float g = m->night ? 0.07f : 0.25f; h.c[0] = h.c[1] = h.c[2] = g; }
        const float a[3] = { LAMP_X - e->at[0], -LAMP_HIGH - e->at[1], az }, u = dot3(a, d)/dot3(d, d), q[3] = { a[0]-u*d[0], a[1]-u*d[1], a[2]-u*d[2] };
        if (u > 0.05f && u < best && dot3(q, q) < 0.09f) { best = u; h.id = STANDS; h.lit = 0; h.c[0] = m->night ? 1 : 0.5f; h.c[1] = m->night ? 0.92f : 0.5f; h.c[2] = m->night ? 0.7f : 0.5f; }
    }
    static const float paint_[3][3] = { {0.30f, 0.42f, 0.62f}, {0.62f, 0.10f, 0.09f}, {0.60f, 0.60f, 0.62f} };
    for (int i = m->seat; i < 3; ++i) {
        const struct pose c = m->car[i]; int f; float p[3]; if (box(e->at, d, c, 0.95f, 1.36f, 0, 2.15f, &f, p) >= best) continue;
        const float lit = m->night ? 0.14f + 0.55f*pool(c.x, c.z, roundf((c.z-8)/LAMP_EVERY)) + (i == 1 ? 0.35f : 0) : 1, cs = cosf(c.yaw), sn = sinf(c.yaw);
        for (int w = 0; w < 4; ++w) {
            const float wx = w & 1 ? 0.78f : -0.78f, wz = w & 2 ? 1.35f : -1.35f, t = box(e->at, d, (struct pose){ c.x + wx*cs + wz*sn, c.z - wx*sn + wz*cs, c.yaw }, 0.12f, 0.64f, 0, 0.32f, &f, p);
            if (t > 0.05f && t < best) { best = t; h.id = OWN+i; h.lit = lit; h.c[0] = h.c[1] = h.c[2] = 0.05f*fmaxf(lit, 0.3f); }
        }
        float t = box(e->at, d, c, 0.92f, 0.95f, 0.28f, 2.1f, &f, p);
        if (t > 0.05f && t < best) {
            const float u = p[0], v = -p[1], g = lit*(f == 4 ? 1.15f : f == 3 ? 0.7f : 1); best = t; h.id = OWN+i; h.lit = lit; for (int j = 0; j < 3; ++j) h.c[j] = paint_[i][j]*g;
            if (f < 3 && v < 0.42f) h.c[0] = h.c[1] = h.c[2] = 0.06f;
            if (f < 3 && fabsf(u) < 0.26f && fabsf(v-0.55f) < 0.07f) h.c[0] = h.c[1] = h.c[2] = 0.74f*lit*(fmodf(u*14 + 28, 1) < 0.5f ? 1 : 0.3f);
            if (f < 3 && fabsf(fabsf(u)-0.68f) < 0.17f && fabsf(v-0.74f) < 0.08f) { h.c[0] = f == 1 ? 0.95f : 1; h.c[1] = f == 1 ? 0.06f : 0.98f; h.c[2] = f == 1 ? 0.04f : 0.9f; }
        }
        t = box(e->at, d, (struct pose){ c.x - 0.1f*sn, c.z - 0.1f*cs, c.yaw }, 0.74f, 1.35f, 0.95f, 1.05f, &f, p);
        if (t > 0.05f && t < best) {
            const float u = p[0], v = -p[1]; best = t; h.id = OWN+i; h.lit = lit; for (int j = 0; j < 3; ++j) h.c[j] = paint_[i][j]*lit*(f == 4 ? 1.15f : 0.8f);
            if ((f < 3 && fabsf(u) < 0.64f && fabsf(v-1.13f) < 0.13f) || (f == 3 && fabsf(v-1.13f) < 0.12f && fabsf(fabsf(p[2])-0.5f) < 0.42f)) { const float g = 0.10f*lit*(fmodf(v*30, 1) < 0.2f); h.c[0] = 0.05f+g; h.c[1] = 0.06f+g; h.c[2] = 0.08f+g; }
        }
    }
    if (best < 1e8f) h.z = best*sqrtf(e->n);
    return h;
}
// Translucent detail laid over the scene without changing its depth or
// motion. FG_SEAT_GLASS=1 fixed, 2 swaying, 3 world, 4 repeating scenery.
// The controls use drive 3 in seat view. The spacing of 4 matches one camera step.
static int pane;
// Modes 5 to 7 test a stationary translucent streak with moving color behind
// it. The two background colors have equal 1:2:1 luminance. Hold the
// light fixed in the world and cross the streak at the last true midpoint.
static struct eye cross_eye;
static float glass_x(const struct moment *m, const struct eye *e, float x, float y) {
    if (pane>=5) return x*(.5f*OW)+537.5f;
    float u = x;
    if (pane == 2) { u -= m->sway[0]; y -= m->sway[1]; }
    if (pane >= 3) {
        const float dx = e->ahead[0] + e->right[0]*x*SL + e->down[0]*y*SL;
        const float dz = e->ahead[2] + e->right[2]*x*SL + e->down[2]*y*SL;
        if (pane==4) return remainderf(atan2f(dx,dz)-.014f,.5f*(float)M_PI/180.f)*.5f*OW/SL;
        y = (e->ahead[1]+e->down[1]*y*SL) / (dz*SL);
        u = dx / (dz*SL) - 0.38f;
    }
    return (u + 0.36f - 0.18f*(y+0.24f))*0.5f*OW;
}
static struct hit shown(const struct moment *m, const struct eye *e, float x, float y) {
    struct hit h = seen(m, e, x, y);
    if ((m->extra & GLOW) && h.id != CABIN && h.id != WHEEL) glow(m, e, x, y, h.c);
    if (pane>=5 && h.id==SKY) {
        const float z=h.z/sqrtf(e->n);
        float P[3], u, v;
        for (int j=0; j<3; ++j) P[j]=e->at[j]+z*(e->right[j]*x*SL+e->ahead[j]+e->down[j]*y*SL);
        const BOOL red=project_(&cross_eye,P,&u,&v) && fabsf(u*(.5f*OW)+537.5f)<1.8f;
        if (pane>=6) {
            // Equal luminance again. The red increase is now balanced by
            // two smaller changes, neither of which reaches 48 levels alone.
            h.c[0]=red ? .55f : .12f; h.c[1]=red ? .12f : .28f; h.c[2]=red ? .11f : .22f;
        } else {
            h.c[0]=red ? .80f : .05f; h.c[1]=.10f; h.c[2]=red ? .05f : .80f;
        }
        if (y>-.34f && y<-.14f && fabsf(glass_x(m,e,x,y))<1.4f) {
            if (pane==9) {
                // Opaque pigment. Its color is independent of the world.
                const float end[]={.12f,.28f,.22f}, pigment=.58f+.80f*(y+.34f);
                for (int j=0;j<3;j++) h.c[j]=(1-pigment)*end[j]+pigment*(j==2 ? .90f : .72f);
            } else {
                const float opacity=pane==7 ? .75f : pane==8 ? .22f+3.0f*(y+.34f) : .25f;
                for (int j=0; j<3; ++j) h.c[j]=(1-opacity)*h.c[j]+opacity*(j==2 ? .90f : .72f);
            }
        }
        return h;
    }
    const float glass_y = y - (pane==2 ? m->sway[1] : 0);
    if (pane && m->seat && h.id!=CABIN && h.id!=WHEEL && glass_y > -0.34f && glass_y < -0.14f
        && (pane < 3 || h.id==SKY) && (pane!=4 || (x>-.50f && x<-.25f)) && fabsf(glass_x(m,e,x,y)) < 1.4f)
        for (int j=0; j<3; j++) h.c[j] = 0.45f*h.c[j] + 0.55f*(j==2 ? 0.90f : 0.72f);
    return h;
}
#define UX(p, size) (((p) - 0.5f*(size))/(0.5f*OW))
static uint8_t *draw(const struct moment *m) { // four samples a pixel, as the screen gets it
    uint8_t *p = malloc(OW*OH*4); assert(p); const struct eye e = eye_of(m);
    dispatch_apply(OH, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^(size_t py) { for (int px = 0; px < OW; ++px) {
        float sum[3] = {0};
        for (int i = 0; i < 4; ++i) { const struct hit h = shown(m, &e, UX(px + (i&1 ? 0.75f : 0.25f), OW), UX((float)py + (i&2 ? 0.75f : 0.25f), OH)); for (int j = 0; j < 3; ++j) sum[j] += fminf(h.c[j], 1)/4; }
        for (int j = 0; j < 3; ++j) p[(py*OW+px)*4+j] = (uint8_t)(255*sum[j] + 0.5f);
        p[(py*OW+px)*4+3] = 255;
    } });
    return p;
}
static BOOL came_from(const struct moment *b, const struct moment *a, const struct eye *eb, const struct eye *ea, const struct hit *h, float x, float y, float to[2]) {
    to[0] = x; to[1] = y;
    if (h->id == CABIN || h->id == WHEEL) {
        float u = x - b->sway[0], v = y - b->sway[1];
        if (h->id == WHEEL) { const float t = a->wheel - b->wheel, rx = u + 0.30f, ry = v - 0.50f; u = rx*cosf(t) - ry*sinf(t) - 0.30f; v = rx*sinf(t) + ry*cosf(t) + 0.50f; }
        to[0] = u + a->sway[0]; to[1] = v + a->sway[1]; return YES;
    }
    const float t = h->z/sqrtf(eb->n); float P[3]; for (int j = 0; j < 3; ++j) P[j] = eb->at[j] + t*(eb->right[j]*x*SL + eb->ahead[j] + eb->down[j]*y*SL);
    if (h->id >= OWN) { // goes with its car
        const struct pose q = b->car[h->id-OWN], r = a->car[h->id-OWN]; const float cb = cosf(q.yaw), sb = sinf(q.yaw), ca = cosf(r.yaw), sa = sinf(r.yaw), u = P[0]-q.x, w = P[2]-q.z, lx = u*cb - w*sb, lz = u*sb + w*cb;
        P[0] = r.x + lx*ca + lz*sa; P[2] = r.z - lx*sa + lz*ca;
    }
    return project_(ea, P, &to[0], &to[1]);
}
// Depth and motion as the title gives them: from this frame (b) to the one before (a), in pixels of the render size.
static struct shot shoot(id<MTLDevice> dev, const struct moment *b, const struct moment *a, const uint8_t *picture_) {
    float (*depth)[1] = malloc(DW*DH*sizeof *depth), (*move)[2] = malloc(DW*DH*sizeof *move); assert(depth && move); const struct eye eb = eye_of(b), ea = eye_of(a);
    dispatch_apply(DH, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^(size_t py) { for (int px = 0; px < DW; ++px) {
        const float x = (px + 0.5f - 0.5f*DW)/(0.5f*DW), y = ((float)py + 0.5f - 0.5f*DH)/(0.5f*DW); const struct hit h = seen(b, &eb, x, y); const int i = (int)py*DW + px;
        float to[2]; const BOOL known = came_from(b, a, &eb, &ea, &h, x, y, to);
        depth[i][0] = h.id == SKY ? 0 : NEARP*(FARP - h.z)/(h.z*(FARP - NEARP));
        move[i][0] = known ? (to[0]-x)*0.5f*DW : 65504; move[i][1] = known ? (to[1]-y)*0.5f*DW : 65504;
    } });
    const struct shot o = { texture(dev, OW, OH, MTLPixelFormatRGBA8Unorm, picture_, 4), texture(dev, DW, DH, MTLPixelFormatR32Float, depth, 4), texture(dev, DW, DH, MTLPixelFormatRG32Float, move, 8) };
    free(depth); free(move); return o;
}
enum { R_ROAD, R_LIGHT, R_STANDS, R_CARS, R_AROUND, R_OWN, R_CABIN, R_BESIDE, R_GLOW, R_BEHIND, R_ALL, R_GLASS, R_TRAIL, R_SHOULDER, R_MLAMP, R_MTRAIL, REGIONS };
static const char *names_[REGIONS] = { "road nearer than 25 m", "edges of light on it", "rails, posts, lamps", "the other cars", "just beside a car", "the camera's own car", "the cabin", "just beside the cabin", "lamps and their glow", "road behind the own car", "the whole picture", "thin pane detail", "pane halo", "detail shoulders", "mirror lamps", "beside reflected lamps" };
static uint16_t *regions_(const struct moment *m) { // of the true middle, a bit for each region
    uint8_t *id = malloc(OW*OH); float *lit = malloc(OW*OH*4), *far_ = malloc(OW*OH*4); uint16_t *o = calloc(OW*OH, 2); assert(id && lit && far_ && o); const struct eye e = eye_of(m);
    dispatch_apply(OH, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^(size_t y) { for (int x = 0; x < OW; ++x) { const struct hit h = seen(m, &e, UX(x+0.5f, OW), UX((float)y+0.5f, OH)); const size_t i = y*OW+x; id[i] = (uint8_t)h.id; lit[i] = h.lit; far_[i] = h.z; } });
    dispatch_apply(OH, dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^(size_t y_) { const int y = (int)y_; for (int x = 0; x < OW; ++x) {
        const int i = y*OW+x, own = id[i]; const BOOL in_ = own == CABIN || own == WHEEL, car = own >= OWN && own <= ONCOMING; BOOL byCabin = NO, byCar = NO, roads = own == ROAD_; float change = 0;
        for (int j = 0; j < 8; ++j) {
            const int r = j < 4 ? BAND : 5, dx = (j&3) == 0 ? r : (j&3) == 1 ? -r : 0, dy = (j&3) == 2 ? r : (j&3) == 3 ? -r : 0, n = MAX(0, MIN(OH-1, y+dy))*OW + MAX(0, MIN(OW-1, x+dx)), there = id[n];
            if (j < 4) { byCabin |= there == CABIN || there == WHEEL; byCar |= there >= OWN && there <= ONCOMING; } else { roads &= there == ROAD_; change = fmaxf(change, fabsf(lit[n]-lit[i])); }
        }
        uint16_t b = 1 << R_ALL;
        if (in_) b |= 1 << R_CABIN; else if (own == OWN) b |= 1 << R_OWN; else if (car) b |= 1 << R_CARS; else if (byCabin) b |= 1 << R_BESIDE; else if (byCar) b |= 1 << R_AROUND; else if (own == STANDS) b |= 1 << R_STANDS;
        else if (own == ROAD_ && far_[i] < 25) b |= roads && change > 0.06f ? 1 << R_LIGHT : 1 << R_ROAD;
        if (!m->seat && own == ROAD_ && y > OH/2) { // (between the camera and its own car, as wide as the car)
            const float P[3] = { m->car[0].x, 0, m->car[0].z }; float cx, cy; if (project_(&e, P, &cx, &cy) && fabsf(UX(x+0.5f, OW)-cx) < 0.95f/((e.at[1]*-1)/fmaxf(UX((float)y+0.5f, OH)*SL + (m->extra ? 0.15f : 0.0875f), 0.05f)*SL) && UX((float)y+0.5f, OH) > cy) b |= 1 << R_BEHIND;
        }
        if (m->extra & GLOW) { float c[3] = {0}; glow(m, &e, UX(x+0.5f, OW), UX((float)y+0.5f, OH), c); if (c[0] > 0.06f && !in_) b |= 1 << R_GLOW; }
        if (pane && m->seat && !in_) {
            const float xx=UX(x+0.5f,OW), yy=UX(y+0.5f,OH);
            if (yy>-.335f && yy<-.145f && (pane<3 || own==SKY) && (pane!=4 || (xx>-.48f && xx<-.27f))) {
                const float u=fabsf(glass_x(m,&e,xx,yy));
                if (u<=1.4f) b |= 1 << R_GLASS;
                else if (u<3) b |= 1 << R_SHOULDER; else if (u<=12) b |= 1 << R_TRAIL;
            }
        }
        if (mirror && own==CABIN) {
            int c=reflection(m,UX(x+.5f,OW)-m->sway[0],UX(y+.5f,OH)-m->sway[1],NULL);
            if (c) b |= 1 << (c==1 ? R_MLAMP : R_MTRAIL);
        }
        o[i] = b;
    } });
    free(id); free(lit); free(far_); return o;
}
struct score { double sum[REGIONS], red[2], bright[2], fine[2][2]; long n[REGIONS], wrong[REGIONS], seams; }; // red: of the lamps, as it came out and as it should be; bright, fine, seams: of the road behind the car, its light, its detail across and down, and the places with an edge that the true picture does not have (more than 14 levels over two pixels)
static int lum_(const uint8_t *p) { return 54*p[0] + 183*p[1] + 19*p[2]; }
static void add(struct score *s, const uint8_t *got, const uint8_t *want, const uint16_t *where) {
    for (int y = OH/2; y < OH-4; ++y) for (int x = 2; x < OW-4; ++x) {
        const int i = y*OW+x; if (!(where[i] >> R_BEHIND & 1)) continue;
        int most = 0; for (int d = 0; d < 2; ++d) for (int j = 0; j < 3; ++j) {
            const int e = d ? 2*OW : 2; int has = 0; for (int o = -2; o <= 2; ++o) { const int q = i + (d ? o*OW : o); has = MAX(has, abs(want[4*(q+e)+j] - want[4*q+j])); }
            most = MAX(most, abs(got[4*(i+e)+j] - got[4*i+j]) - has);
        }
        s->seams += most > 14;
    }
    for (int i = 0; i < OW*OH; ++i) {
        int most = 0, all = 0; for (int j = 0; j < 3; ++j) { const int d = abs(got[4*i+j] - want[4*i+j]); all += d; most = MAX(most, d); }
        for (int r = 0; r < REGIONS; ++r) if (where[i] >> r & 1) { s->sum[r] += all/3.0; ++s->n[r]; s->wrong[r] += most > 24; }
        if (where[i] >> R_GLOW & 1) { s->red[0] += got[4*i]; s->red[1] += want[4*i]; }
        if (where[i] >> R_BEHIND & 1 && where[i+1] >> R_BEHIND & 1 && i + OW < OW*OH && where[i+OW] >> R_BEHIND & 1) for (int j = 0; j < 2; ++j) {
            const uint8_t *q = (j ? want : got) + 4*i; s->bright[j] += lum_(q); s->fine[j][0] += abs(lum_(q+4)-lum_(q)); s->fine[j][1] += abs(lum_(q+4*OW)-lum_(q));
        }
    }
}
static void keep(const char *folder, int d, BOOL seat, const char *what, const uint8_t *p) {
    char f[1024]; if (snprintf(f, sizeof f, "%s/seat-%d-%s-%s.ppm", folder, d, seat ? "seat" : "chase", what) >= (int)sizeof f) return;
    FILE *o = fopen(f, "wb"); if (!o) return; fprintf(o, "P6\n%d %d\n255\n", OW, OH); for (int i = 0; i < OW*OH; ++i) fwrite(p + 4*i, 1, 3, o); fclose(o);
}
// Sample the same fixed crossing as glass 6, with a gradual change
// in opacity along the streak. Ignore gaps and discontinuities in source
// or ground truth. A hard choice between two colors would leave a seam.
static BOOL paneRamp(int on,const uint8_t *a,const uint8_t *b,const uint8_t *mid,
                     const uint8_t *got,const uint16_t *where) {
    int count=0, links=0, peak=0, previous=-2;
    double error=0;
    for (int y=0;y<OH;y++) {
        const int i=y*OW+422,j=4*i;
        if (!(where[i]&(1u<<R_GLASS))) continue;
        if (pane==9) {
            if (memcmp(a+j,b+j,3) || memcmp(b+j,mid+j,3)) return NO;
        } else if (b[j+2]<86 || a[j+2]<86 || b[j]>170 || a[j]>170 || mid[j]<138 ||
            mid[j+2]>215 || abs((int)a[j]-b[j])>2) return NO;
        ++count;
        int input=0,jump=0;
        for (int c=0;c<3;c++) {
            error+=abs((int)got[j+c]-mid[j+c]);
            if (previous!=y-1) continue;
            const int k=j+c,l=k-4*OW;
            input=fmax(input,fmax(abs((int)b[k]-b[l]),fmax(abs((int)a[k]-a[l]),abs((int)mid[k]-mid[l]))));
            jump=fmax(jump,abs(((int)got[k]-mid[k])-((int)got[l]-mid[l])));
        }
        if (previous==y-1 && input<=2) { ++links; if (jump>peak) peak=jump; }
        previous=y;
    }
    const double mae=error/(3.*fmax(1,count));
    printf("pane ramp arm %d samples %d links %d MAE %.3f peak residual jump %d\n",on,count,links,mae,peak);
    if (count<160 || links<150) return NO;
    if (!on) return YES;
    return pane==9 ? error==0 : peak<=12 && mae<20.0;
}
static BOOL run(id<MTLDevice> dev, id<MTLCommandQueue> queue, int d, BOOL seat, const char *folder) {
    struct maker m[2] = {{0}}; struct score off[3] = {{{0}}}; float step[2][64]; int found[2] = {0}, ground[2] = {0}; BOOL ok = YES; const int frames = drives[d].frames, last = mirror==16 ? 12 : mirror==6 || (mirror==8 || mirror>=10) ? 8 : scored_(d);
    double cross_mae[2]={0};
    if (pane>=5) {
        const struct moment ref=moment_of(d,frames-1.5f,seat);
        cross_eye=eye_of(&ref);
    }
    const BOOL control=(mirror>=5 && mirror<=12) || mirror>=15;
    uint8_t *base = control ? malloc(OW*OH*4) : NULL;
    if (control && !base) return NO;
    for (int on = 0; on < 2; ++on) {
        cabin = on; shade = on ? 2 : 1; traffic = on ? 2 : 0; lamp = on ? 2 : 1;
        if (mirror) {
            // Hold every other feature fixed on both arms.
            cabin = 1; shade = 2; traffic = 2; lamp = 2; mirror_enabled = on;
        }
        if (pane>=5) {
            // Change glass tracking alone.
            cabin=1; shade=2; traffic=2; lamp=2; mirror_enabled=0; glass_enabled=on;
        }
        if (!ready(&m[on], dev, queue, YES)) return NO;
        m[on].keys = [dev newBufferWithLength:m[on].keys.length options:MTLResourceStorageModeShared]; if (!m[on].keys) return NO; // (to read the step from)
    }
    struct shot a = {0}; uint8_t *older = NULL;
    for (int n = 0; n < frames; ++n) @autoreleasepool {
        const struct moment now = moment_of(d, n, seat), before = moment_of(d, n-1, seat); uint8_t *p = draw(&now); const struct shot b = shoot(dev, &now, &before, p); const BOOL scored = n >= frames - last;
        if (n) {
            const struct moment half = moment_of(d, n-0.5f, seat); uint8_t *want = scored ? draw(&half) : NULL; uint16_t *where = scored ? regions_(&half) : NULL;
            if (scored) add(&off[2], p, want, where); // (the newer frame shown in place of a generated one)
            // Repeat one valid, fast-moving pair with only the previous
            // history marked cut. The prior picture must no longer help.
            // Restore the input slot before the ordinary scored dispatch.
            if (mirror==13 && n==frames-3) {
                uint8_t *cut[2];
                for (int on=0; on<2; ++on) {
                    struct maker *h=&m[on];
                    const int input=h->now;
                    uint32_t *state=h->held[input].contents;
                    const uint32_t saved=*state;
                    if ((saved & 5u)!=1u || h->latest[input]!=a.picture || !h->prior[input]) return NO;
                    *state=saved|4u;
                    cut[on]=make(h,a,b,513);
                    *state=saved;
                    h->now=input;
                    if (!cut[on]) return NO;
                }
                if (memcmp(cut[0],cut[1],OW*OH*4)) { fprintf(stderr,"reflection crossed cut\n"); ok=NO; }
                else printf("prior cut rejected, checking clean replay\n");
                free(cut[0]); free(cut[1]);
            }
            for (int on = 0; on < 2; ++on) {
                uint8_t *q = make(&m[on], a, b, 513); if (!q) return NO;
                if (pane>=8 && n==frames-1) {
                    ok &= paneRamp(on,older,p,want,q,where);
                } else if (pane>=5 && n==frames-1) {
                    int count=0, kept=0;
                    double err=0;
                    for (int y=0; y<OH; ++y) {
                        const int i=y*OW+422, j=4*i;
                        if (!(where[i] & (1u<<R_GLASS))) continue;
                        const BOOL valid = pane==7
                            ? older[j+2]>180 && older[j]<150 && p[j+2]>180 && p[j]<150 && want[j]>170 && want[j+2]>175
                            : pane==6
                            ? older[j+2]>90 && older[j]<80 && p[j+2]>90 && p[j]<80 && want[j]>140 && want[j+2]<85
                            : older[j+2]>195 && older[j]<70 && p[j+2]>195 && p[j]<70 && want[j]>185 && want[j+2]<80;
                        if (!valid) {
                            fprintf(stderr,"invalid projected crossing at row %d\n", y);
                            return NO;
                        }
                        ++count;
                        kept+=pane==7 ? q[j+1]>130 && q[j+2]>160 : q[j]>q[j+2]+(pane==6 ? 50 : 90);
                        for (int c=0; c<3; ++c) err+=abs((int)q[j+c]-want[j+c]);
                    }
                    if (count<160) { fprintf(stderr,"empty crossing, %d samples\n",count); return NO; }
                    cross_mae[on]=err/(3.0*count);
                    printf("crossing arm %d %s %d/%d MAE %.2f\n",on,pane==7 ? "opaque" : "red",kept,count,cross_mae[on]);
                    if (pane==7) {
                        // Retaining the measured streak is within 16 codes.
                        // Losing it to the red background misses by about 99.
                        if (on) ok &= kept>=0.95*count && cross_mae[1]<20.0;
                    } else ok &= kept>=0.95*count && cross_mae[on]<36.0;
                    if (on) {
                        ok &= cross_mae[1]<=cross_mae[0]+0.5;
                        // The bare moving background can have the right hue but lacks the streak.
                        if (pane==6) ok &= cross_mae[1]<15.0;
                    }
                }
                const uint32_t *w = (const uint32_t *)m[on].keys.contents + 4*DW*DH + 4; // CAM_AT
                step[on][n] = ((const float *)w)[11]; if (scored) { found[on] += (w[36] & 2u) != 0; ground[on] += (*(const uint32_t *)m[on].held[m[on].now].contents & 1u) != 0; add(&off[on], q, want, where);
                    if (mirror || (pane && on)) {
                        struct score pair={0}; add(&pair,q,want,where);
                        printf("pair %d trial %d near %08x",n,on,w[39]);
                        for (int r=mirror ? R_MLAMP : R_GLASS; r<(mirror ? REGIONS : R_MLAMP); r++)
                            printf("  %.2f/%5.1f%%",pair.sum[r]/fmax(pair.n[r],1),100.0*pair.wrong[r]/fmax(pair.n[r],1));
                        printf("\n");
                    }
                }
                if (folder && n == frames-1) keep(folder, d, seat, on ? "now" : "before", q);
                if (base && !on) memcpy(base,q,OW*OH*4);
                else if (base && memcmp(base,q,OW*OH*4)) {
                    fprintf(stderr,"changed control %d at pair %d\n",mirror,n);
                    ok=NO;
                }
                free(q);
            }
            if (folder && n == frames-1) { keep(folder, d, seat, "older", older); keep(folder, d, seat, "newer", p); keep(folder, d, seat, "true", want); }
            free(want); free(where);
        }
        free(older); older = p; a = b;
    }
    free(older); free(base);
    printf("%s, %s\n", drives[d].what, seat ? "from the driver's seat" : "from behind the car");
    for (int on = 0; on <= HAS_CABIN; ++on) printf("  %-8s step found in %d of %d, the last %.2f of %.2f m, the ground in %d\n", on ? "now" : "before", found[on], last, step[on][frames-1], drives[d].step, ground[on]);
    printf("  %-24s %8s   newer frame       before            now\n", "levels off, plainly wrong", "pixels");
    for (int r = 0; r < REGIONS; ++r) {
        const double n = off[0].n[r] ? off[0].n[r] : 1; if (off[0].n[r] < (mirror==14 && r==R_MLAMP ? 300 : 400)) continue;
        const double e[3] = { off[0].sum[r]/n, off[1].sum[r]/n, off[2].sum[r]/n }, w[3] = { 100*off[0].wrong[r]/n, 100*off[1].wrong[r]/n, 100*off[2].wrong[r]/n };
        const BOOL fine = !HAS_CABIN || (e[1] <= e[0] + 0.5 && w[1] <= w[0] + 1.0 && (r != R_BEHIND || e[1] <= e[2] + 0.3)); ok &= fine; // (behind the own car never worse than the newer frame held still)
        printf("  %-24s %8ld  %6.2f %5.1f%%  %6.2f %5.1f%%", names_[r], off[0].n[r]/last, e[2], w[2], e[0], w[0]); if (HAS_CABIN) printf("  %6.2f %5.1f%%  %s", e[1], w[1], fine ? "ok" : "WORSE"); printf("\n");
    }
    if (mirror && (off[1].n[R_MLAMP]<(mirror==14 ? 300 : 400) || off[1].n[R_MTRAIL]<400)) return NO;
    if (mirror && !control) for (int r=R_MLAMP; r<=R_MTRAIL; ++r) {
        ok &= off[1].sum[r] < .85*off[0].sum[r] && off[1].wrong[r] < .9*off[0].wrong[r];
        ok &= off[1].sum[r] < off[2].sum[r] && off[1].wrong[r] < off[2].wrong[r];
    }
    if (mirror==13 || mirror==14) {
        // Fast narrow lights must retain their bright center and leave
        // neither endpoint behind on the mirror.
        for (int r=R_MLAMP; r<=R_MTRAIL; ++r)
            ok &= off[1].wrong[r] < 0.05*off[1].n[r];
    }
    if (pane && seat) {
        if (off[1].n[R_GLASS]<400 || off[1].n[R_TRAIL]<400 || off[1].n[R_SHOULDER]<400) return NO;
        // A very thin line barely changes whole-frame MAE. Require both
        // recall on the line and suppression of displaced copies separately.
        const double miss = (double)off[1].wrong[R_GLASS]/off[1].n[R_GLASS];
        const double copy = (double)off[1].wrong[R_TRAIL]/off[1].n[R_TRAIL];
        ok &= miss < (pane==1 ? 0.05 : pane==2 ? 0.30 : 0.28);
        ok &= copy < (pane<3 ? 0.02 : 0.01);
    }
    if (HAS_CABIN) { // The step itself has to be right, and from the seat the whole picture nearer to the truth for it.
        const BOOL right = found[1] == last && fabsf(step[1][frames-1] - drives[d].step) < 0.02f*drives[d].step + 0.004f, nearer = !seat || (control ? off[1].sum[R_ALL]==off[0].sum[R_ALL] : off[1].sum[R_ALL] < off[0].sum[R_ALL]);
        // The road near the car goes with the car's speed, and an oncoming car is where it was (by day; at night only its lamps show).
        const double road = off[1].sum[R_ROAD]/fmax(off[1].n[R_ROAD], 1); const BOOL runs = road < (drives[d].extra ? 1.8 : 1.2), there = d || off[1].sum[R_CARS] < 0.7*off[0].sum[R_CARS];
        if (!runs) printf("  the road near the car does not go with it\n"); if (!there) printf("  the other cars are not where they were\n"); ok &= runs && there;
        if (off[1].n[R_BEHIND] >= 400) {
            printf("  road behind the own car, light, detail across and down, %% of the true:");
            for (int i = 0; i < 3; ++i) { const struct score *s = &off[(i+2)%3]; printf("  %s %.1f %.0f %.0f", i == 0 ? "newer frame" : i == 1 ? "before" : "now", 100*s->bright[0]/s->bright[1], 100*s->fine[0][0]/s->fine[1][0], 100*s->fine[0][1]/s->fine[1][1]); }
            const double seams[3] = { 100.0*off[0].seams/off[0].n[R_BEHIND], 100.0*off[1].seams/off[1].n[R_BEHIND], 100.0*off[2].seams/off[2].n[R_BEHIND] }; const BOOL whole = seams[1] <= seams[0] + 0.3;
            printf("\n  edges in it that are not there: newer frame %.2f%%, before %.2f%%, now %.2f%%  %s\n", seams[2], seams[0], seams[1], whole ? "ok" : "TORN"); ok &= whole;
        }
        if (off[1].n[R_GLOW] >= 400) {
            const double share[3] = { 100*off[0].red[0]/off[0].red[1], 100*off[1].red[0]/off[1].red[1], 100*off[2].red[0]/off[2].red[1] }; const BOOL steady = fabs(share[1]-100) < (drives[d].extra & CALM ? 1.5 : 4); // (ordinary traffic, or three times as fast)
            printf("  the lamps' light, %% of the true: newer frame %.1f, before %.1f, now %.1f  %s\n", share[2], share[0], share[1], steady ? "ok" : "THEY BLINK"); ok &= steady;
        }
        if (!right) printf("  the camera's step is not found\n"); if (!nearer) printf("  no nearer to the true picture\n"); ok &= right && nearer;
    }
    return ok;
}
int main(int count, char **args) { @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice(); id<MTLCommandQueue> queue = [dev newCommandQueue]; if (!queue || count < 3) return 2;
    pane = getenv("FG_SEAT_GLASS") ? atoi(getenv("FG_SEAT_GLASS")) : 0;
    mirror = getenv("FG_SEAT_MIRROR") ? atoi(getenv("FG_SEAT_MIRROR")) : 0;
    if (getenv("FG_SEAT_RED")) {
        if (strcmp(getenv("FG_SEAT_RED"),"1") || !mirror) { fprintf(stderr,"FG_SEAT_RED=1 needs a mirror case\n"); return 2; }
        red_lights=1;
        puts("Red reflection, moving or blinking with the selected mirror pattern");
    }
    if (mirror && (mirror<1 || mirror>21 || (mirror>=17 && !red_lights) || !HAS_CABIN || pane || atoi(args[1])!=3 || strcmp(args[2],"seat"))) {
        fprintf(stderr,"FG_SEAT_MIRROR=1..21 needs --drive 3 --view seat and a compatible bridge (17..21 also need FG_SEAT_RED=1)\n"); return 2;
    }
    if (pane && (pane<1 || pane>9 || (pane>=5 && !HAS_CABIN) || atoi(args[1])!=3 || strcmp(args[2], "seat"))) {
        fprintf(stderr,"FG_SEAT_GLASS=1..9 needs --drive 3 --view seat\n"); return 2;
    }
    const BOOL ok = run(dev, queue, atoi(args[1]), !strcmp(args[2], "seat"), count > 3 ? args[3] : NULL); printf("  %s\n", !HAS_CABIN ? "measured only" : ok ? "passed" : "FAILED"); return !ok;
} }
OBJC
} > "$tmp/seat.m"
xcrun clang -O2 -fobjc-arc -framework Foundation -framework Metal "$tmp/seat.m" -o "$tmp/seat"
bad=0
for d in $drives; do
    for v in $views; do
        if [ -n "$out" ]; then "$tmp/seat" "$d" "$v" "$out" || bad=1; else "$tmp/seat" "$d" "$v" || bad=1; fi
    done
done
[ "$bad" = 0 ] || exit 1
echo 'FG driver seat checks passed'
