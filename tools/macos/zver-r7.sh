# VIctory-SebMac 1.0.0 (Zver R7). The launcher and matched runs use this file.
export VICTORY_METAL_PULL_SIMD=1
export VICTORY_FRAMEGEN_PAIR=1
export VICTORY_METALFX_FAST_PACK=1
export VICTORY_METAL_SHARPEN_TILE=1
export VICTORY_METAL_SHARPEN_LIMIT=1
export VICTORY_METAL_SHARPEN_LINEAR=1
export VICTORY_FRAMEGEN=mvfg
export VICTORY_FAULT_TRACKING=0
# Check a bounded set of atlas candidates even when the sparse samples match.
export VICTORY_METAL_VERIFY_UNTRACKED=2048x2048@1
# Recheck the first CPU write to a blank atlas during scene startup.
export VICTORY_METAL_VERIFY_FIRST_SCENE=1
# Keep 64 total rotating checks. Compare small pictures in full and again on reuse.
export VICTORY_METAL_SMALL_LOOKS=shared
export VICTORY_OUTPUT=1920x1080
export VICTORY_UI_SIZE=1920x1080
export VICTORY_MIPS_ON_CARD=1
export VICTORY_METAL_TEX_MIP_DROP=0
export VICTORY_METAL_TEX_MIP_COPY_REMADE=1
export VICTORY_PIPELINE_WAIT_MS=50
# Fill gaps in the shader preparation list supplied by older R7 launchers.
export VICTORY_METAL_PREPARE_R7=1
# Keep Metal sampler LOD bias and the converter's second bias in step.
export VICTORY_METAL_MSC_FLAGS=0x48f
export VICTORY_SAMPLER_SECOND_BIAS=1
export VICTORY_MSC_COMPUTE_UNORM=1
export VICTORY_METAL_SERIAL_COMPUTE=0
export VICTORY_METAL_MESH_PULL=1
export VICTORY_METAL_MESH_PULL_AHEAD=1
export VICTORY_F16_HOST=1
export VICTORY_LEGACY_MUL=plain
export VICTORY_HOST_DAZ=1
export VICTORY_HALVES_GROUP_SKIP=1
export VICTORY_METAL_CLAMP_NO_SPLIT=1
# Diagnostic only. Splitting visibility work did not resolve lamp flicker.
export VICTORY_METAL_CULL_CUT=0
export VICTORY_METAL_RR_FRAG_WAIT=3
export VICTORY_METAL_HOLD_RELEASE=1
export VICTORY_METAL_STREAM_FAST=1
export VICTORY_METAL_TAKE_DIRTY_BATCH=1
export VICTORY_METAL_DIRECT_READ=1
export VICTORY_METAL_VIEWED_FAST=1
export VICTORY_METAL_DETILE_FAST=1
export VICTORY_METAL_BG_REFRESH=1
export VICTORY_FAST_MINMAX=1
export VICTORY_HALVES_FAST_FIRST=1
export VICTORY_MSC_STAGE_FLAGS=1
export VICTORY_METAL_MERGE_PASSES=1
export VICTORY_METAL_RT_LAZY_USAGE=1
export VICTORY_METAL_UPSCALER=metalfx
export VICTORY_TURN_LIMIT_PATCH=1
export VICTORY_SHADOW_TYPED_EVICT=120
export VICTORY_SHADOW_TYPED_REFILL=1
export VICTORY_MIRROR_PUT_OFF=1
export VICTORY_BUILDING_SHORT=1
export VICTORY_METAL_MESH_PULL_MORE=clip,linked
export VICTORY_FLOAT_EMU=plain
export VICTORY_METAL_CLEAR_PAST_BARRIER=1
export VICTORY_METAL_TILE16=1
export VICTORY_DSTORAGE_INFLATE=libdeflate
export VICTORY_DSTORAGE_INFLATE_CACHE=512
export VICTORY_DSTORAGE_BATCH=oldest
# The title's threads that record a frame's draws run first and are not turned down for the time they run; file delivery
# right below them (ds: file delivery alone).
export VICTORY_THREAD_PRIORITY=record_fixed
# The title's idle threads can run while macOS fills the efficiency cores (Spotlight after a restart), until its world is drawn.
export VICTORY_STARTUP_FLOOR=world
# A start that stands still before its menu writes down what it waits for (log only).
export VICTORY_STARTUP_REPORT=1
export VICTORY_METAL_BG_NO_WAIT=1  # a frame no longer waits for a look at textures that still runs beside it
export VICTORY_HEAP_SYNC_PRIORITY=2  # the threads a frame waits for before it is submitted are not kept off the cores while streaming
export VICTORY_BUILDING_HOLDER_FIRST=1  # nor is a slower thread that they wait for because it holds the memory lock alone
export VICTORY_FRAME_WAIT_DIRECT=1  # a frame that is late keeps its core, and one on time does not wait for Wine's server to wake it
export VICTORY_METAL_NULL_GUARD=1
export VICTORY_METAL_NOBOUNDS=922e1d0ee1e19a85,be6ce5d849d51127,ab5455fc6abb804f,191ecaed66eea3b1,660814153af43185,8bbcbda6008eaa37,f8f50ab85e7b10bb,c4183d3cbee28e8e
export VICTORY_RCP_FAST=1
export VICTORY_METAL_BLEND_ONES=1
export VICTORY_VIEW_SHAPE_PADDING=2
export VICTORY_METAL_INIT_PROBE_RAYS=1
export VICTORY_CONSERVATIVE_HIZ=1
export VICTORY_AMBIENT_FLOOR=0.3
export VICTORY_METAL_AMBIENT_OPT=depth,g84,area
export VICTORY_DEPTH_TWIN_GROUPS=1  # synchronize compute-written lamp maps before bindless reads
export VICTORY_METAL_NIGHT_CONTACT=1  # stabilize the night ambient floor on nearby surfaces
export VICTORY_AMBIENT_SKY=0.36,0.05,0.4
# Optional profiling is opt-in. Metal counters attach sample buffers
# to encoders and resolve them on completion. Keep the normal five-second
# frame and delivery summaries without collecting per-encoder samples.
export VICTORY_CPU_LOAD=0
export VICTORY_METAL_CACHE="$HOME/Library/Caches/VIctory-SebMac/dev-r7"
# The translation cache is versioned separately from R6 and the player prefix.
export VICTORY_CACHE_DIR="Z:$(printf '%s' "$HOME/Library/Caches/VIctory-SebMac/translated-dev-r7" | tr '/' '\\')"
export VICTORY_GAME_DIR="${VICTORY_GAME_DIR:-$HOME/Games/VIctory/game-view}"
export VICTORY_DATA_DIR='C:\vmdata-zver-launcher'
export VICTORY_EXPOSURE_REALTIME=1
# No fixed waits at startup. Stop pressing Enter when the world arrives.
export VICTORY_KEYS=menu:Enter:3
# Keep the working set of streamed levels on this 64 GiB M1 Max.
export VICTORY_KEPT_MIPS_MB=4096
export VICTORY_MIP_PREVIEW=1
# Only exact, recorded read-only views can substitute for a coarse resident chain.
export VICTORY_MIP_FINE_PREVIEW=1
export VICTORY_MIP_REUSE_TAIL=1
export VICTORY_MIP_EARLY_VIEW=1
export VICTORY_DSTORAGE_BCPACK_DIRECT=1
export VICTORY_FRAMEGEN_STABLE=1
# Generated pictures: fill the gaps fast near objects leave from the background around them.
export VICTORY_FRAMEGEN_FILL=1
# Full screen at the first picture (docs/macos.md), the 16:9 picture kept in proportion on a 16:10 display, below the notch.
export VICTORY_METAL_FULLSCREEN=1
export VICTORY_HIDE_CURSOR=1  # no mouse pointer over the picture; a connected controller leaves the mouse alone
# v0.1.6. Leave cutscene depth alone unless the player asks for the bar workaround.
export VICTORY_NO_DEPTH_WRITE=''
export VICTORY_VM_REGION_SHORT=1  # query mapping bounds and protection without scanning resident pages
export VICTORY_DSTORAGE_CHECK=1
export VICTORY_DSTORAGE_LIMIT=1  # ask Wine about shorter sections of large allocations
export VICTORY_SHADER_CLEAN=0  # experimental on Apple family 7
export VICTORY_ROAD_NORMAL_BIAS=0  # optional softer bridge deck normals
export VICTORY_SKIP_INTRO=1  # the studio's film ends with its first frame: straight on to the loading screen
export VICTORY_METAL_PRESENT_ASPECT=fit
export VICTORY_METAL_PRESENT_STRENGTH=1.0  # the picture fitted to the screen keeps more of its fine detail

# Only the observed transition programs need the quad mask. Keep full
# coverage for screen passes, lighting, UI and unrecognised masks.
export VICTORY_LOD_MASK_PS=085d374c5a795549,0f875cb82084eaae,34f783abb39d3bea,3711fdad456538a1,3ec62ecabb36f1d2,43e24028d4a1faef,4a45195a99ac14f7,508693cae88bae04,573d1857e903fab5,57a27c5e2e1d62a9,63051e97862e7dad,64ea0f3428db6a24,6590393ed93ff071,7bdefdfde461f6e3,84fa3f0e36ec63f4,89afedb5b7720e76,8b901a7fb38c169b,909d7b7af414d9e0,939cfeb940ab3530,a2a7199b20d1ae04,e5e9af2bbd2c006a,e6194b7e8d9c145c,ee41ebc3eb3fbbdc,ee78da6862364ddd
export VICTORY_HIZ_GUARD=1
# The occlusion estimate uses reversed depth. Leave room for camera motion.
export VICTORY_HIZ_MARGIN=35
export VICTORY_LOD_SCALE=1.12
# Retain smaller objects and vehicle detail longer as the camera moves.
export VICTORY_SMALL_CULL=0.50
export VICTORY_VEHICLE_LOD_BIAS=0.35

# Tested together on copied saves (December 2026).
export VICTORY_RELEASE_TOGETHER=1
export VICTORY_MIRROR_VIEW_NOLOCK=1
export VICTORY_PAIR_LATE_NULL=1
export VICTORY_METAL_PARTIAL_UNMAP=1
export VICTORY_FOG_FIX=1
export VICTORY_METAL_BARRIER_AFTER_PIPES=d511f57ab09c0a90
export VICTORY_METAL_CLEAR_BARRIER=1
export VICTORY_METAL_INT_CLEARS=1
export VICTORY_FRAMEGEN_RIM=1
export VICTORY_FRAMEGEN_EDGES=1
export VICTORY_LIST_UPLOAD_WARM=640
export VICTORY_WATER_FIX=1
export VICTORY_HALVES_EXACT_FIRST=1
export VICTORY_DISPATCH_WAIT=1
export VICTORY_LOD_MASK_ALL=1
export VICTORY_METAL_LOD_HISTORY=1
export VICTORY_SPEED_DETAIL_PATCH=1
export VICTORY_METAL_CONSERVATIVE=1
export VICTORY_METAL_RETINA=1
export VICTORY_METAL_CPU_PICTURES=1
export VICTORY_METAL_CONSERVATIVE_GRID=40x23
export VICTORY_METAL_NARROW_OR=1
export VICTORY_FRAMEGEN_CAMERA=1
# The step of the camera is found from what goes past it, not from its own car or, from the driver's seat, the cabin.
export VICTORY_FRAMEGEN_CABIN=1
# Other cars are generated where they were at that time, not in the middle of their way over the screen.
export VICTORY_FRAMEGEN_TRAFFIC=2
export VICTORY_FRAMEGEN_PLANE=1
export VICTORY_FRAMEGEN_LIGHT=1
# The road the camera's own car hides is remembered: the pictures in between keep it whole behind the car.
export VICTORY_FRAMEGEN_ROAD=1
# Check both sides of a gap before replacing a post streak with the revealed surface.
export VICTORY_FRAMEGEN_UNCOVER=1
# Follow moving lines backed by neighboring samples in both pictures.
export VICTORY_FRAMEGEN_TRACK=1
# Keep trim out of the history of road markings below the rear bumper.
export VICTORY_FRAMEGEN_TRAIL=1
# Follow overhead wires over open sky in generated pictures.
export VICTORY_FRAMEGEN_WIRES=1
# Combine writes to the same projected pixel within a full SIMD group.
export VICTORY_FRAMEGEN_COALESCE=1
# The picture itself (visual pass, 24 December 2026); each of them is off with =0.
export VICTORY_FRAMEGEN_DETAIL=1  # generated frames: the fine detail of the real ones
export VICTORY_FRAMEGEN_SHADE=2  # generated frames: road under trees and between street lamps keeps its light and shade
export VICTORY_FRAMEGEN_LAMP=2  # generated frames: light that stands still on the screen, the red of the tail lamps too, stays where it is at night
export VICTORY_METALFX_WIRES=1  # wires and thin masts reach MetalFX as lines, not as strings of beads
export VICTORY_METALFX_DITHER=1  # the dots at the edges of shadows are evened out before MetalFX
export VICTORY_METAL_UPSCALER_SHARPEN=0.6  # drawn drives keep 2 to 5 % more of the detail than with 0.4 and edges stay clean; the launcher's slider wins
export VICTORY_METALFX_REACTIVE=1  # limit stale color on newly uncovered road
export VICTORY_METALFX_FOLIAGE=1
# Replace nonfinite color samples before they enter the temporal history.
export VICTORY_METALFX_REPAIR=1
# Keep measured depth bounds optional until generated edges also improve.
export VICTORY_METALFX_EDGE_BOUNDS=0
export VICTORY_FRAMEGEN_QUEUE=1
export VICTORY_FRAMEGEN_PACE=seen
export VICTORY_FRAMEGEN_HITCH=1
# Allow 14–35 ms for the display callback after the generated frame is ready and due.
export VICTORY_FRAMEGEN_HAND=1
# Real frames as in v0.1.7. With 1 two of them wait their turn: they reached the screen 8 ms later in drives (22 ms in the
# slowest tenth) and were hardly more even for it (27 December 2026).
export VICTORY_FRAMEGEN_ORDER=0
# M3 Max through M5 Max opt into VICTORY_METAL_UPSCALE_QHD and
# VICTORY_METAL_CONTACT_RAYS from their profiles. Standard leaves both off.
# F7 opens the session menu. All visual and control effects start off.
export VICTORY_MOD_MENU=1
# Avoid recording controller activity or crash memory during ordinary play.
export VICTORY_INPUT_WATCH=0
export VICTORY_CRASH_TRAIL=0

# Speedups from ZverDVD 0.4.0 (NOTICE.md; docs/macos.md has each switch). VICTORY_THREAD_PRIORITY above is one of them.
# The 32 dispatches in ZverDVD 0.6.5 (098a8d38) preserve the lighting
# cache for small surfaces and restore another lighting pass from 0.5.0.
# Skip only when the replacement lighting and alpha settings both match.
export VICTORY_METAL_SKIP_DISPATCH=0b66319d2ec8ee68,14264103296aa43a,1b6fe0fd2e81c2dc,27eda70a9b51b1b7,2fe078146e7045ff,321cc098721d9ca3,3506a565e0d3a428,3592426e3e9142d8,3a3c2b3f2364d207,4a1a6cda9de2974b,5a51983c7d66607b,5ed77e9e8f084dea,6200a2bc2cf0e9e8,68c2568ad0d4f2eb,715da27a0501263f,75b2d419d73bf6e6,76c35de1c2444e67,7ec32976ba4a1227,81560230fcde2b0a,8463df89f38deca1,93fb87bdc7295d2b,a119712dc08b0171,ad20c49d82b0501b,b2efa9e53e9aa087,ba8d7e9186d13c60,bf59ac28a62312e6,cf7a9d328289d2a8,cfd83392ec9ae408,dd300c5b7ad5fad2,e947e7be26d05c57,f607780aa8e502d0,fb351395fc26d2d8
export VICTORY_METAL_RECT_VERTEX=1  # rectangles are drawn by their own vertex program, without a mesh program
export VICTORY_METAL_NOBOUNDS_ALL=1  # compute programs without the converter's bounds checks; their writes stay inside their views
export VICTORY_NOFENCE=1  # the light in fog: its 32 programs read a texture without a fence until they first write it
export VICTORY_HALVES_SITE_SLOTS=1  # one barrier fewer in the programs of the sun's shadows
# Two Metal buffers can cover the same bytes of a larger mapping.
export VICTORY_METAL_COPY_OVERLAP=1
export VICTORY_METAL_COPIES_IN_COMPUTE=1  # small copies stay in the compute encoder that is open
export VICTORY_METAL_PULL_ONE_ENC=1  # the work before a pass goes into one encoder
export VICTORY_HEAP_SYNC_CACHE=thread2  # what a view was made is kept by thread
export VICTORY_HEAP_SYNC_TYPED=1  # and so are typed buffer views
export VICTORY_SLOT_COUNT_LOCAL=1  # counters are added up by thread
# From ZverDVD 0.5.0 (NOTICE.md). VICTORY_THREAD_PRIORITY above is one of them.
export VICTORY_METAL_R8_ATOMICS=1  # on an M1 Max the marks of see-through things wrote past their texture's end, into its neighbours
export VICTORY_FAULT_PRIORITY=1  # Rosetta's page-fault thread runs before the title's: a fault no longer waits behind busy threads
export VICTORY_HAIR_TABLES=1  # hair no longer flashes in another character's colour
export VICTORY_TYPED_VIEW_SWEEP=1200  # views of buffers that nothing names any more are let go: less memory in a long session
export VICTORY_ARGS_PLAN=1  # a program's arguments are filled in by a plan made once
export VICTORY_SLOT_NULLS=1  # empty references are written from what their records gave once
export VICTORY_METAL_PULL_ONCE=1  # pulled geometry writes each primitive once
export VICTORY_METAL_PULL_IN_TITLE=1  # and goes into the title's open compute encoder
# Corrections from there.
export VICTORY_RANGE_ALLOCATOR_FIX=1  # two of the title's threads no longer get the same piece of memory
export VICTORY_AUDIO_STEADY=1  # sound does not stop when its buffer is full for a moment
export VICTORY_AUDIO_PACING=1  # preserve short mixer waits after a result poll
export VICTORY_SPATIAL_QUEUE=1  # adaptive 48 kHz output for static spatial streams
export VICTORY_XMA_FAST=1  # precomputed decode tables, same output samples
export VICTORY_XMA_FIRST=1  # the decoder of the voices runs level with the mixer that reads them
export VICTORY_AUDIO_REPORT=1  # log only: every five seconds how close the sound came to running dry
export VICTORY_EXIT_BY_HOST=1  # the game's process cannot hang at its end

# Adapted from ZverDVD 0.6.5 (098a8d38). These settings keep R7's
# render size, detail, audio pacing and generated-frame safeguards.
# Changes to translation also change the shader preparation identity.
export VICTORY_SHADER_F16_CONST=1
export VICTORY_F16_NEAREST=1
export VICTORY_MED3_NAN=1
export VICTORY_LEGACY_ZERO=1
export VICTORY_GATHER_CLAMP=1
export VICTORY_CUBE_ARRAYS=1
export VICTORY_FAR_TREES_FENCE=1
export VICTORY_SHADOW_TILE_WAVES=1
export VICTORY_HALVES_ORDER=1
export VICTORY_HALVES_LDS_ORDER=fd46520032208bed,9809b8d965b04935,a2f1004f8d6d7aad,bdf438d5731d36cc
export VICTORY_CLASS_BITS=1
export VICTORY_NORM_PRODUCTS=1
export VICTORY_NUMBER_CHAINS=1
export VICTORY_GUARD_CHAINS=1
export VICTORY_OWN_LAMPS=1
export VICTORY_LOW_OR=1
export VICTORY_TYPED_FUSE=1
export VICTORY_LDS_BOUNDS=1
export VICTORY_SRV_GVN=1
export VICTORY_LAST_STEP=1
export VICTORY_BARRIER_PAIRS=1

# Wait for single-use startup materials, then let short compilations
# through without starving older pipelines.
export VICTORY_ONE_TIME_DRAWS=1
export VICTORY_SHORT_FIRST=1
export VICTORY_HEAP_SYNC_CALLER=1
export VICTORY_FAST_KEYS=1
export VICTORY_HEAP_TABLES_LAZY=1
export VICTORY_MARKS_CHECKED=1
export VICTORY_METAL_INDIRECT_ZEROS=1
export VICTORY_METAL_HASH_MIX=1
export VICTORY_METAL_GROUP_SIZE=1
export VICTORY_METAL_BUF_HEAP_MB=64
export VICTORY_METAL_NO_APP_NAP=1
export VICTORY_METAL_PULL_LEAN=reads
export VICTORY_METAL_PULL_SHARE=1
export VICTORY_METAL_TILE_KINDS=1

# Restrict replacements to the supported formats, programs and views.
export VICTORY_METAL_UNORM_CLEARS=1
export VICTORY_D16S8_BIAS=1
export VICTORY_METAL_SHADOW_PAIRS=1
export VICTORY_METAL_SMALL_PASSES=1
export VICTORY_AMBIENT_LAYERS=1
export VICTORY_AMBIENT_POINTS=1
# Keep the light from crossing a thin post or the edge of a window.
export VICTORY_AMBIENT_POSTS=1
export VICTORY_AMBIENT_COVERAGE=1
export VICTORY_AMBIENT_GRID=1
export VICTORY_AMBIENT_BULBS=1
export VICTORY_WIRE_OVERLAY=1
export VICTORY_METAL_UPSCALE_WAIT=1

# Streaming, recovery and sound on x86-64 Wine.
export VICTORY_MIP_GAP_REPAIR=1
export VICTORY_MIP_NO_VIEW=1
export VICTORY_MIP_POOL_OWED=1
export VICTORY_XMEM_RESERVATIONS=1
export VICTORY_XMEM_BATCH=1
export VICTORY_ROW_BOUNDS=1
export VICTORY_BCPACK_FAST=wide
export VICTORY_DSTORAGE_REREAD=1
export VICTORY_NULL_QUEUE_PORT=1
export VICTORY_SOUND_SSE=1
export VICTORY_XMA_LEAN=1

# A smaller 3D picture for more frames a second, chosen by the player: this file holds 1152x648, 1024x576 or 960x540.
# Without it, or with anything else in it, the title renders 1280x720. The output stays 1920x1080. All sides divide by 4:
# at an odd width (a scale of 0.58, 1113x626) dotted lines stand in window glass. (Last in this file: the lamp grid has a
# cell for 32x32 pixels and must follow.) Tests set VICTORY_PLAYER_OPTIONS=0 and never read it.
player="$HOME/Library/Application Support/VIctory-SebMac/1.0.0-R7/render-size"
if [ "${VICTORY_PLAYER_OPTIONS:-1}" = 1 ] && [ -f "$player" ]; then
    case "$(head -c 12 "$player" | tr -d ' \r\n')" in
        1152x648) export VICTORY_RENDER_SIZE=1152x648 VICTORY_METAL_CONSERVATIVE_GRID=36x21 ;;
        1024x576) export VICTORY_RENDER_SIZE=1024x576 VICTORY_METAL_CONSERVATIVE_GRID=32x18 ;;
        960x540) export VICTORY_RENDER_SIZE=960x540 VICTORY_METAL_CONSERVATIVE_GRID=30x17 ;;
    esac
fi
unset player
