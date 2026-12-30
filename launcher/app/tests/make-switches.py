#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Writes Resources/switches.json: every VICTORY_ switch the source reads, for the launcher's page "All switches".

usage: make-switches.py SOURCE_TREE PACKAGE OUT.json

The texts come from docs/macos.md, tools/macos/zverdvd/flags.json, the comments where a switch is read, and WORDS below, in
the order WORDS, docs, comment, catalogue. A switch without any text gets none: its place in the source is named instead.
The values of the installed profile come from a dry run of the package itself, in an invented home: nothing is started.
"""
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile

ROOT, PACKAGE, OUT = (pathlib.Path(a).resolve() for a in sys.argv[1:4])
NAME = re.compile(r"VICTORY_[A-Z0-9_]*[A-Z0-9]")

# Set by the launcher or the package for their own use. A wrong value could write into another copy (OwnLine.kept in Core.swift).
KEPT = {
    "VICTORY_DATA_DIR", "VICTORY_GAME_DIR", "VICTORY_PLAYER_OPTIONS", "VICTORY_SET", "VICTORY_METAL_DLL", "VICTORY_MSC_LIB",
    "VICTORY_CACHE_DIR", "VICTORY_METAL_CACHE", "VICTORY_BCPACK_TABLES", "VICTORY_PILOT",
}

# Plain words where the source's own are too short, too long or need its context, a line each:
# name without VICTORY_ | accepted values, by semicolons; - for none | what it does | one more line, or nothing
WORDS = {}
for line in """
OUTPUT | 1280x720;1664x936;1920x1080;2560x1440;3840x2160 | The size of the picture the game puts out. It has to be one of its own modes. | VICTORY_UI_SIZE has to be changed with it.
OUTPUT_4K | 1;0 | Apply the 4K layout and render budget when output is set to 3840×2160. | Automatically enabled at 4K. This setting alone does not select the output resolution.
FFX_SCALE | 0.5 to 1;WIDTHxHEIGHT | Choose the internal FidelityFX render size for 3840×2160 output. | Higher sizes can exhaust graphics memory. Use 2560x1440 for the usual 4K render budget.
UI_SIZE | 1280x720;1664x936;1920x1080;2560x1440;3840x2160 | The size the game draws its menus and its HUD for. | It goes with VICTORY_OUTPUT.
RENDER_SIZE | WIDTHxHEIGHT | The size the 3D picture is drawn at before it is enlarged: the shape of the output, half to twice its size, at most 3840x2160. | VICTORY_METAL_CONSERVATIVE_GRID has to follow: one cell for 32x32 pixels, rounded up.
RENDER_SCALE | 0.5 to 2 | The size the game draws at, as a share of the output. VICTORY_RENDER_SIZE says it in pixels. | Some shares give odd widths, with dotted lines in window glass. VICTORY_RENDER_SIZE avoids that.
CONSOLE | series-s;series-x | The console the game is told it runs on. Series X means its heavier settings. | Only Series S was tried on this Mac.
SERIES_S | 1 | The game sees an Xbox Series S, with its lighter settings. | This build says it with VICTORY_CONSOLE.
UPSCALER | 6;7 | Which upscaler the game picks: its own (6) or FidelityFX (7). |
UPSCALER_PATCH | 1;0 | Lets the game reach the upscaler that the layer answers on the Series S profile. |
METAL_UPSCALER | metalfx;probe | What enlarges the 3D picture to the output's size: Apple's MetalFX, or nothing but a note in the log (probe). |
METAL_UPSCALER_SHARPEN | 0 to 1 | How strongly the enlarged picture is sharpened. 0 is none, 0.2 when it is not set. |
METAL_UPSCALER_JITTER | x,y | What the small shift of each frame is multiplied by before the upscaler gets it. | Only 1,1 fits this build.
METALFX_FAST_PACK | 1;0 | A shorter way to hand the picture to MetalFX and take it back. |
METALFX_WIRES | 1;0 | Wires and thin masts are drawn as lines before MetalFX takes the picture, not as strings of beads. |
METALFX_DITHER | 1;0 | The dots at the edges of shadows are evened out before MetalFX takes the picture. |
METALFX_EDGE_BOUNDS | 4;2;0 | Reduce color trails under hard moving edges with up to four depth samples. | Uses MetalFX sharpening with wire or shadow preparation at 1.5× to 2× scaling. Use 0 for the previous behavior.
METALFX_REACTIVE | 1;0 | Reduce trails left by passing cars and shadows on newly uncovered road. |
METALFX_REPAIR | 1;0 | Repair invalid color samples before upscaling when both sides agree on the surface. | Requires wire or shadow cleanup. An explicit input clamp takes priority.
IMPOSTER_MIP_BIAS | 1;0 | Try a sharper distant tree atlas in Standard at 1080p. | Experimental. Can increase shimmer and texture traffic.
METALFX_FOLIAGE | 1;0 | Keep distant foliage steady during fast pans when both depth layers move together. | Requires the reactive mask and a supported camera projection.
METALFX_CLEAN_INPUT | 1;0 | Broken pixels (negative or endless brightness) are cleaned before MetalFX takes the picture, so that they do not spread. | Shares the wire or dither pass when available. Otherwise it adds one pass per frame.
METAL_SHARPEN_LIMIT | 1;0 | Keeps the sharpening from drawing bright or dark rims at hard edges. |
METAL_SHARPEN_LINEAR | 1;0 | Protect bright HDR highlights and uniform color channels on either side of a light. | Requires the sharpening limit and MetalFX.
METAL_SHARPEN_TILE | 1;0 | The sharpening reads each pixel once for a whole tile. The same picture, faster. |
METAL_UPSCALE_QHD | 0;1 | Requests a bounded cubic filter on the 1080p scene before the HUD. | Experimental. Needs Smooth scaling and a fitted picture of at least 2560 × 1440. Pixel Art bypasses the filter. Frame Blend filters both matching inputs.
METAL_CONTACT_RAYS | 0;1 | Requests short Metal rays against visible surfaces only. | Experimental. Requires Apple GPU family 9 support, Metal ray tracing and fresh depth data from the R7 lighting estimate.
METAL_PRESENT_SHARP | 1;0 | How the finished picture is fitted to the display: smooth and slightly sharpened (1, also when not set) or pixel by pixel (0). |
METAL_PRESENT_STRENGTH | 0 to 2 | How strongly the finished picture is sharpened where it is fitted to the display. 0.4 when it is not set. | It has no effect with VICTORY_METAL_PRESENT_SHARP=0.
METAL_PRESENT_ASPECT | fit | Keeps the picture in 16:9 with black bars. Without it the picture is stretched to the whole display. |
METAL_FULLSCREEN | 1;0 | The game goes to full screen with its first picture. |
METAL_RETINA | 1;0 | The game's window has all the pixels of the display, not half of them in each direction. |
METAL_DISPLAY_SYNC | 1;0 | 0 shows pictures without waiting for the display. That can tear the picture. |
METAL_FPS_OVERLAY | 1;0 | The small frame rate counter on the picture. 0 hides it. |
WINDOW_SECONDARY | 1;x,y | Opens the game on the other display: the only second one (1) or the one that holds a point of the desktop. |
WINDOW_MAX | WIDTHxHEIGHT | The largest window the game may open. The size of the 3D picture stays the same. |
PRESENT_PLANE | number | Which of the game's two pictures is shown as the base, counted from 0. |
PRESENT_COMPOSITE | 1;0 | Lays the game's HUD picture over the 3D picture. Without it the HUD is missing. |
PRESENT_MAX | WIDTHxHEIGHT | The finished picture is fitted into this size. |
FRAMEGEN | mvfg;metalfx;0 | Shows one generated frame between two real ones: with the layer's own generator (mvfg), Apple's (metalfx) or not at all (0). |
FRAMEGEN_MAX | 24 to 480 | Caps the refresh rate used to decide when to interpolate. MVFG normally uses the display rate. |
WIRE_OVERLAY | 1;0 | Draw supported overhead wires at output resolution with scene depth. | The original wires stay in the scene if the overlay cannot be made.
WIRE_OVERLAY_ONCE | 1;0 | Draw supported wires only in the overlay. | 0 also keeps the game's original wires in the scene.
WIRE_OVERLAY_STEADY | 1;0 | Remove the camera's subpixel offset before drawing wires. | 0 moves the coverage after drawing.
WIRE_OVERLAY_SAMPLES | 4;8;16 | Set the number of coverage samples for a wire pixel. | 4 is standard. More samples need extra draws.
WIRE_OVERLAY_OPACITY | number | Multiply the wire opacity from the game. | 4 is standard. 0 ignores that opacity.
WIRE_OVERLAY_DARK | 0 to 1 | Limit how bright wires can be relative to the background. | 0.2 is standard. 0 uses the chosen color alone.
WIRE_OVERLAY_COLOR | grey or red,green,blue | Choose the linear color that wires darken toward. | The default is 0.05 for each channel.
WIRE_OVERLAY_GAIN | number | Scale wire coverage. | The default is 0.85.
WIRE_OVERLAY_BIAS | 0 to 1 | Adjust relative depth tolerance where a wire meets the scene. | The default is 0.01.
WIRE_OVERLAY_FADE | metres | Fade wires out at this distance on reversed depth cameras. | 250 metres when drawn once and 140 when also left in the scene. 0 disables fading.
WIRE_OVERLAY_JITTER | 1;0;-1 | Remove the upscaler's offset (1), leave it alone (0), or add it (-1). |
FRAMEGEN_HITCH | 1;0 | Show the real frame immediately after a long gap. | MVFG skips interpolation above both 95 ms and 2.2 times the median of the last five frame times.
FRAMEGEN_PACE | seen;even;0.1 to 1 | The rhythm the frames are shown in: seen and even keep it regular, a number like 0.80 shows real frames sooner but less evenly. |
FRAMEGEN_PAIR | 1;0 | Real and generated frame are handed to the display as a pair, in the right order. |
FRAMEGEN_QUEUE | 1;0 | Frames go to the display by a queue of their own, so that none is left out. | It cannot be compared by GPU time, only by real frames a second.
FRAMEGEN_FREE | 1;0 | Finished frames are handed to the display without waiting for the thread that sends the game's work to the GPU. | It needs _QUEUE.
FRAMEGEN_FIRST | 1;0 | The thread that hands frames to the display goes before all others, so that none comes late. |
MOD_MENU | 1;0 | Press F7 in the game to change the view and controls for this session. | Requires R7 v0.1.7 or later with the Mod Menu. On a media keyboard use Fn+F7.
FRAMEGEN_HAND | 1;0 | Limit the wait for a generated frame when the display takes too long to report it. | Uses 14–35 ms with _PAIR=1, _QUEUE=1 and _PACE=seen.
FRAME_LATE | 1;log;2 to 40 | The game begins its next frame a little later where it would only wait for the GPU, so that the picture follows the controls sooner. A number is how many milliseconds of work the GPU keeps in hand (10). |
FRAMEGEN_ORDER | 0;1 | With 1, two real frames may wait their turn while the game is ahead of the GPU. They reach the screen a little later. | Needs _PAIR=1, _QUEUE=1 and _PACE=seen.
FRAMEGEN_LIGHT | 1;0 | Keeps your car's own shadow whole in generated frames. | It needs _CAMERA and _PLANE. Faint outlines remain.
FRAMEGEN_WIRES | 1;0 | Reduce doubled overhead wires against open sky in generated frames. | Requires 2× frame generation, camera tracking, a separate HUD and the wire overlay. Supports SDR output up to 1920×1080.
FRAMEGEN_UNCOVER | 1;0 | Reduce streaks behind fast-moving poles when both frames show the same background. | Needs _ROAD. Set to 0 for the earlier behavior.
FRAMEGEN_TRAIL | 1;0 | Reduce bumper trails on moving road markings just behind your car. | On with stable road generation. Set to 0 for the earlier behavior.
FRAMEGEN_TRACK | 1;0 | Preserve moving detail such as lines on a rear window when both frames agree on its position. | Needs _ROAD. Set to 0 for the earlier behavior.
FRAMEGEN_COALESCE | 1;0 | Combine matching pixel updates when moving objects project onto the same area. | Needs _ROAD. Use 0 for separate updates.
FRAMEGEN_DETAIL | 1;0 | Generated frames keep the fine detail of the real ones. | It needs _ROAD.
FRAMEGEN_SHADE | 2;1;0 | Road under trees and between street lamps keeps its light and shade in generated frames, without torn patches around your car. | It needs _ROAD. Set to 1 for the earlier behavior.
FRAMEGEN_LAMP | 2;1;0 | At night the light around your car, the red of its tail lamps too, stays with the car in generated frames instead of running away with the road. | It needs _ROAD. Set to 1 for the earlier behavior.
FRAMEGEN_CAMERA | 1;0 | Works out how the camera itself moved, so that what stands still stays sharp in generated frames. |
FRAMEGEN_CABIN | 1;0 | Works out the camera's movement from the road and what stands beside it, not from your own car or its dashboard. | Needs _CAMERA. Set to 0 for the earlier behavior.
FRAMEGEN_TRAFFIC | 2;1;0 | Other cars that come closer or drive away appear where they really were in generated frames. | Needs _CAMERA. With 1 a car ahead can still shift in bends. Set to 0 for the earlier behavior.
FRAMEGEN_PLANE | 1;0 | Generated frames are made without the HUD, so that text does not smear. |
FRAMEGEN_STABLE | 1;0 | Parts of the picture that do not move are taken over as they are. |
FRAMEGEN_FILL | 1;0 | Fills the gaps that near, fast things leave with the background around them. |
FRAMEGEN_RIM | 1;0 | Keeps the shadow at the lower edge of the picture from being carried along with the road. |
FRAMEGEN_EDGES | 1;0 | Removes checkered patterns at the edges of near, fast things. |
LOD_SCALE | 0.05 to 1.5 | How far away detailed models are drawn. The game's own is 1. Higher means farther, with more to draw. |
SMALL_CULL | 0.25 to 16 | From which size on small things are left out. The game's own is 1. Lower keeps more of them. |
VEHICLE_LOD_BIAS | -2 to 4 | How long vehicles keep their detailed model. The game's own is 0. Higher is longer. |
SPEED_DETAIL_PATCH | 1;2 | Takes out the game's cut of texture detail above about 100 km/h. 2 is a smaller form of it. |
TURN_LIMIT_PATCH | 1;0 | Takes out a limit in the game that makes the picture smear when the camera turns fast. |
METAL_TEX_MIP_DROP | 0;1;2;3 | How many of the finest texture steps are left out. 0 is full detail; each step needs about a quarter of the memory. |
METAL_TEX_MIP_COPY_REMADE | 1;0 | Textures made again with more detail are also right where the game copies them. |
KEPT_MIPS_MB | megabytes | How much texture detail is kept for when you come back to a place. |
MIPS_ON_CARD | 1;0 | Texture detail is loaded straight into the GPU's own textures. |
MIP_PREVIEW | 1;0 | Shows a coarser texture until the fine one is there, not an empty one. |
MIP_FINE_PREVIEW | 1;0 | While a texture loads, its finest step that is already there is shown. |
MIP_REUSE_TAIL | 1;0 | Reuse matching coarser texture levels already in graphics memory. | Only applies to compatible textures.
MIP_EARLY_VIEW | 1;0 | Show the final detail level of a complete texture as soon as its view changes. | Leaves overlapping updates and incomplete textures on their usual schedule.
MIP_GAP_REPAIR | 1;0 | Keep a complete lower-resolution texture visible and retry missing detail levels on the next update. |
MIP_NO_VIEW | 1;0 | Skip a texture detail update if the texture has no view to change. |
MIP_POOL_OWED | 1;0 | Carry a shortfall in the texture streaming budget forward until more memory is returned. |
MIPS_OUTSIDE_LOCK | 1;0 | Prepare texture memory and layouts outside the lock shared with drawing threads. | Requires VICTORY_MIPS_ON_CARD=1.
MIPS_TEXTURE_EARLY | 1;0 | Create the Metal texture earlier while its detail levels load. | Can do extra work for textures released before use.
ROW_BOUNDS | 1;0 | Track updated texture rows by checking the ends of each row. |
MAPDATA_BUDGET | 2 to 200 | How much time of a frame the game may use to put new pieces of the map in place, as a multiple of its own limit. |
MAPDATA_EVICT | 1;0 | Removes pieces of the map that are no longer needed, in place of the game. |
HAIR_TABLES | 1;0 | Hair keeps its own colour while people come and go. |
LOD_MASK_ALL | 1;0 | Every draw follows the game's dither mask, so that models change over softly. |
METAL_LOD_HISTORY | 1;0 | Prepare previously used model transitions when the graphics pipeline queue is idle. | Requires an explicit cache folder and sample masks for all draws.
LOD_MASK_PS | list of programs | The draws of these programs follow the game's dither mask, so that models change over softly. | VICTORY_LOD_MASK_ALL covers it.
SCREEN_PASS_WAIT | seconds, up to 25 | How long programs that draw the whole screen may keep a frame waiting while they are translated. 0 is not at all. |
POSTFX_VIGNETTE | 0 | 0 leaves out the darker corners of the picture. | The next start translates some programs again.
POSTFX_DARK_EDGES | 0 | 0 leaves out the dark band around the picture. | The next start translates some programs again.
POSTFX_DOF | 0 | 0 leaves out the blur of what is near or far (depth of field). | The next start translates some programs again.
POSTFX_HEAT_HAZE | 0 | 0 leaves out the shimmer of hot air. | The next start translates some programs again.
POSTFX_AIM_VIGNETTE | 0 | 0 leaves out the darkening while aiming or moving fast. |
AMBIENT | estimate;1;0 | Replaces the game’s indirect lighting with a scene estimate (estimate), constant light (1) or no light (0). |
AMBIENT_FLOOR | 0 to 1 | The least soft light a dark place gets. Higher makes shadows and rooms brighter. |
AMBIENT_LAYERS | 1;48;0 | Keep separate lighting estimates for nearby and distant surfaces. | Use 1 for a 64×36 grid or 48 for a 48×27 grid.
AMBIENT_POINTS | 1;0 | Sample both near and far surfaces along thin edges so they pick up less light from the background. | Uses the depth cache for estimated lighting.
AMBIENT_POSTS | 1;0 | Keep light on narrow posts and gaps steady as the camera moves. | Uses the estimated lighting depth cache and edge samples.
AMBIENT_COVERAGE | 1;0 | Separate light from surfaces that share a sample at the edges of poles and windows. | Requires lighting layers and area sampling.
AMBIENT_GRID | 1;0 | Smooth changes in reflected light as narrow objects cross lighting tiles. | Requires estimated lighting and cached depth.
AMBIENT_BULBS | 1;0 | Sample tiny isolated surfaces that share a lighting tile with a wall or the sky. | Uses the Standard 1280 × 720 lighting path.
AMBIENT_GATHER4 | 1;0 | Process four lighting cells per loop iteration. | Optional. The full unroll setting takes precedence.
AMBIENT_SKY | gain,least,power;off | How strongly the soft light follows the sky: its gain, the least of it at night, and its curve. |
AMBIENT_LEVEL | number | The strength of the soft light while it does not follow the sky (0.6). |
AMBIENT_TINT | red,green,blue | The colour of the constant soft light (1,0.98,0.94). |
AMBIENT_SHADE | strength,radius,near,tangent | How dark corners and creases get, and how far that reaches in metres. |
AMBIENT_LEFT | multiple | How much of the light the game worked out itself counts beside the estimate. |
AMBIENT_AIR | multiple | Limits how bright fog and air may get against the light around them. |
AMBIENT_MIX | mean,turn,least,most | How the soft light of a spot is put together from the whole picture and its surroundings. |
AMBIENT_REFLECT | 0 to 1 | The most a reflection may hold, as a share of the light around. 0 leaves reflections alone. |
AMBIENT_REFLECT_FLOOR | 0 to 1 | The least light a reflection gets, so that metal does not turn black. |
AMBIENT_SETTLE | milliseconds,jump | How fast the soft light follows a change. |
AMBIENT_FAST_PACK | 1;0 | A shorter way to store the soft light. |
DEPTH_TWIN_GROUPS | 1;0 | Refresh depth maps after grouped writes, including lamp shadows. |
METAL_NIGHT_CONTACT | 1;0 | Stabilize night shading where objects meet the ground. Uses the Standard sky settings. |
METAL_AMBIENT_OPT | depth,g84,area | Sample small lights across each cell to reduce flicker. Without area, keep the older sparse sampling. |
EXPOSURE_REALTIME | 1;0 | The eye gets used to light and dark in real time. Without it, white after a cut lasts for many seconds. |
ALPHA_LIGHT | 0;scale | Controls the game’s lighting in fog, glass and hair. Set to 0 to clear it. |
RAY_SKIP | activate,shadow | Skips two of the game’s original ray tracing steps. Contact shading is a separate pass. |
MOUSE | 1;0 | The mouse moves the camera, aims and shoots. 0 turns it off. |
MOUSE_SENS | above 0 | How fast the mouse turns the camera. 1 is the normal speed. |
AUTO_DRIVE | 1;0 | The mouse changes to driving by itself when you sit in a car. 0 turns that off. |
STICK_DEADZONE | 0 to 0.9 | How far a stick has to move before it counts, as a share of its way. |
PAD_RUMBLE | 1;0 | Controller vibration. 0 leaves it out. |
ONE_PAD | 1;0 | Keyboard, mouse and controller count as one controller, so that you can change between them at any time. |
HOST_PADS | 0 | 0 leaves controllers out. Only keyboard and mouse then count. |
INPUT_LATCH | 1;0 | A short press between two frames is not lost. |
INPUT_REFOCUS | 1;0 | Keys that are held while the game's window comes to the front do not count until you let go. |
HIDE_CURSOR | 1;0 | Hides the mouse pointer over the game's picture, and leaves the mouse alone while a controller is connected. |
SKIP_INTRO | 1;0 | Skips the studio's 15-second film before the loading screen. Every other film plays whole. |
INPUT_WATCH | 1;0 | Writes to the log what the controller reports while something is pressed. |
PAD_REARM | 1;0 | Wakes a controller whose readings have stopped. |
PAD_STALE_REST | seconds, from 5 | Lets go of everything on a controller that has reported nothing new for this long. |
DUALSENSE | 1;0 | Reads PlayStation controllers directly, by cable or Bluetooth. |
DS_RUMBLE | 1;0 | Vibration on a PlayStation controller as on the PS5. | It needs VICTORY_DUALSENSE=1.
DS_TRIGGERS | 1;0 | The adaptive triggers and the light bar of a PlayStation controller. | It needs VICTORY_DUALSENSE=1.
DS_HAPTICS | 1;0 | The fine haptic feedback of a DualSense. | It needs VICTORY_DUALSENSE=1.
DS_HAPTICS_GAIN_DB | -24 to 24 | The strength of the haptic feedback in decibels (8 when not set). |
PROMPTS | playstation;auto;xbox | Which button pictures the game shows. auto follows the controller. |
KEYS | menu:KEY:SECONDS | Presses a key in the start menus until the world is there. Empty: you press it yourself. |
SILENT_AUDIO | 1;0 | The game plays without sound. |
AUDIO_PACING | 1;0 | Uses timed waits for short pauses after audio mixer polls. Try this if sound breaks up under load. |
AUDIO_STEADY | 1;count;0 | A sound buffer that is full for a moment is tried again, so the sound does not stop. count only counts how often that happens. |
SPATIAL_QUEUE | 1;0 | Buffers 48 kHz static spatial audio to smooth out uneven mixer updates. Adds a short delay. Unsupported streams use the host renderer. |
XMA_FAST | 1;0 | Prepares lookup tables for the audio decoder to reduce repeated work. |
APU_THREADS | 0;1;2;3;4 | Choose how many workers decode Opus audio packets. | With 0, the thread submitting the packets decodes them itself.
SOUND_SSE | 1;0 | Use vector arithmetic for supported XMA, Opus and audio effect calculations. |
XMA_LEAN | 1;0 | Reuse audio buffers and gather runs of XMA packets for each voice. |
NULL_QUEUE_PORT | 1;0 | Reject requests for a queue port when the caller supplied no queue. |
XMA_FIRST | 1;0 | Sounds are decoded ahead of other work, so that voices do not fall silent when the game is busy. |
AUDIO_REPORT | 1;0 | Notes in the log how close the sound came to running dry. |
DSP_RAMP | 1;0 | Smooths commanded volume changes within blocks of mono convolution effects. |
DSP_GAIN | number | The loudness of televisions, phone calls and echo (2). |
DSP_CONVOLVE | 1;0 | Works out echo and the sound of televisions and phone calls. 0 leaves them silent. |
TIME_STEP_MAX | over 0.067 up to 2 seconds | How much time may pass in the game in one frame. Higher keeps the game at real speed below 15 frames a second. | Physics and animation then take larger steps than the game was made for.
NO_HANG_WATCHDOG | 1;0 | Turns off the game's own watchdog, which ends it when it seems to hang. |
EXIT_BY_HOST | 1;0 | macOS ends the game's process, so that it cannot hang when you quit. |
RANGE_ALLOCATOR_FIX | 1;0 | Two of the game's threads can no longer be given the same piece of memory. | Only for the game's version 1.0.2.1. Any other version is left as it is.
PAUSE_WATCH | 1;0 | Notes in the log when the game holds the world still while the picture goes on. |
STEP_OVER | pool;addresses | Steps over a stop the game makes on purpose when one of its lists is full. |
CRASH_TRAIL | 1;0 | Keeps about the last minute in memory and writes it to a file if the game crashes. | Measured cost: 0.02 ms a frame.
CPU_LOAD | 1;0 | Writes a line a minute on how busy the processor is. |
THREAD_PRIORITY | record_fixed;record_high;record_fixed_alone;ds;title | Give priority to drawing at a fixed level (record_fixed), drawing at a high level (record_high), loading files (ds) or background work (title). | Fixed priority requires v0.1.6.
STARTUP_FLOOR | world;always | The game's background threads can run while macOS is busy, until the world is there (world) or in play too (always). | Use with record_fixed or record_high.
STARTUP_REPORT | 1;0 | Notes in the log what a start waits for when it stands still before the menu. |
QOS | 1;app;0 | Starts the game with the system's highest priority. |
METAL_HIGH_PRIORITY | 0;1;2;submit | The threads that hand work to the GPU go first (1), and those that prepare textures as well (2). submit puts the one that sends the work before all others. |
METAL_QOS | 1;0 | Threads that hand over or show pictures stay on the fast processor cores. |
METAL_PREPARE_R7 | 1;0 | Prepare missing R7 pipelines before play when using an older launcher. | Keeps the order of the local list. A valid list is still required.
PIPELINE_WAIT_MS | milliseconds | How long a frame waits for a program that is not translated yet. Longer: fewer gaps in the picture, more jerks. |
PIPELINE_WAITED_FAST | 1;0 | Programs that a frame waits for are translated first. |
DISPATCH_WAIT | 1;0 | Calculations wait for their program and are never left out. That prevents damage that would stay in the picture. |
DSTORAGE_INFLATE | libdeflate;miniz | Which library unpacks the game's files. libdeflate is the faster one. |
DSTORAGE_INFLATE_CACHE | megabytes | Keeps unpacked pieces, for when the game asks for them again. |
DSTORAGE_BATCH | 1;oldest;0 | Prefer the shortest remaining batch (1), prefer earlier status requests (oldest), or disable batching (0). | Oldest is experimental.
DSTORAGE_BCPACK_DIRECT | 1;0 | Unpacks textures without a detour through new memory. |
DSTORAGE_ORDER | 1;0 | File requests are done in the order the game made them. |
DSTORAGE_SKIP_ADLER | 1;0 | Leaves out the check of unpacked data. |
DSTORAGE_OPTIONS | 1;0 | File queues are sent only when the game says so, as on the console. |
METAL_NOBOUNDS | list of programs | The heavy programs in this list run without checking each memory access. It saves about 1.4 ms a frame. | A wrong list can read wrong memory. Watch gpu_errors in the log.
METAL_NOBOUNDS_ALL | 1;0 | All the programs that calculate run without checking each memory access. What they write still stays inside its own buffer. |
METAL_BOUNDS_KEEP | list of programs | These programs keep their memory checks. | It goes with VICTORY_METAL_NOBOUNDS_ALL=1.
METAL_SKIP_DISPATCH | list of programs | Skip the selected lighting calculations when the layer supplies their replacement. | Requires VICTORY_AMBIENT=estimate, VICTORY_ALPHA_LIGHT=0, no original light mixed in and no ambient probe. Counter clears always run.
METAL_RECT_VERTEX | 1;0 | Rectangles of light and weather are drawn as plain triangles. The same picture, faster. |
METAL_COPY_OVERLAP | 1;0;count | Order overlapping compute copies across buffers that share an address range. | Requires METAL_COPIES_IN_COMPUTE. The count option only records dependencies.
METAL_COPIES_IN_COMPUTE | 1;0 | Small copies are made between calculations, so that the GPU does not stop for them. |
METAL_PULL_IN_TITLE | 1;0 | Reuse the current compute encoder for mesh work when barriers and fences allow it. |
METAL_PULL_ONCE | 1;0 | Write the geometry for each primitive once during mesh processing. |
METAL_R8_ATOMICS | 1;0 | Use wider storage for single-channel textures written by atomic operations. |
TYPED_VIEW_SWEEP | 1200;hold;count | Release unused texture views after the specified number of frames. | The standard delay is 1,200 frames.
SLOT_NULLS | 1;0;check | Reuse the recorded values for empty resource slots. |
FAULT_PRIORITY | 1;0;log | Prioritize the thread that handles memory faults under Rosetta. |
ARGS_PLAN | 1;0;check | Prepare each pipeline’s argument layout once and reuse it when encoding draws. |
METAL_PULL_ONE_ENC | 1;0 | The preparations for a drawing step are handed to the GPU in one piece. |
METAL_PULL_SHARE | 1;0 | Reuse the compute pipeline for matching mesh translations. | Static sampler tables and sorted or merged draws keep separate pipelines.
METAL_PULL_LEAN | reads;reads,f16 | Store only the vertex channels used to draw the surface. | The f16 option also packs values that are already 16 bits. Requires mesh pulling.
METAL_LIGHT_EVERY | 2 | The estimate of indirect light is made for every second frame. The light is then a frame late half the time. |
METAL_ANISOTROPY | 2;4;8;16;1 | Raise the sample count for existing anisotropic textures in the world. | Applies only to ordinary dynamic samplers that already request more than one sample. Higher values can cost GPU time. 1 keeps the original count.
NO_ALPHA_IS_ONE | 1;0 | Read the unused channel of B8G8R8X8 as opaque. | For shader reads only. Keep real alpha on BGRA textures.
METAL_UNORM_CLEARS | 1;0 | Clears some textures to the exact values the console would. |
NOFENCE | 1;0;all;list of programs | Avoid an extra wait when a compute shader reads a texture before writing to it. | Use 1 for selected fog shaders.
METAL_CONSERVATIVE_GRID | COLUMNSxROWS;1 | The grid lamps and fog are sorted into: one cell for 32x32 pixels of the 3D picture. | It has to fit VICTORY_RENDER_SIZE, or lamps flicker.
METAL_CONSERVATIVE | 1;0 | Draws some shapes over every pixel they touch, as the console does. |
METAL_BUDGET_GB | gigabytes | Above this much GPU memory, unused memory is given back at once. For Macs with little memory. |
GPU_BUDGET_MB | megabytes | How much memory textures may take. |
RAM_LOW | 0 to 0.5 | From which share of free memory on textures are given up. It goes with VICTORY_RAM_FREE. |
RAM_FREE | 0 to 0.5 | How much memory is freed when it gets tight. It goes with VICTORY_RAM_LOW. |
SKIP_PIPELINES | list of programs | Leaves out everything these programs draw. |
NO_DEPTH_WRITE | edc1cad8ffb79bc9 | Suppress depth writes for the letterbox shader. | May reduce edge blur but cause indoor glare.
SHADER_CLEAN | 1;0 | Run extra shader optimization passes before translation. | Experimental. Changing this requires new translations.
JUDGE_SEEDS | number | Choose how many additional inputs the shader test interpreter checks. | Test builds only.
SHADER_CLEAN_PASSES | 31;223;449 | Choose the original optimizations (31), the extended local set (223), or passes focused on reducing group waits (449). | Requires VICTORY_SHADER_CLEAN=1. These passes can lengthen cold starts.
ROAD_NORMAL_BIAS | 0;1;2;3;4 | Soften grooves in concrete bridge decks to reduce rings in headlights. | Experimental. Zero preserves full detail.
SAMPLER_SECOND_BIAS | 1;0 | Apply the second texture detail offset requested by the game. | Requires converter mask 0x48f. Try 0 if distant textures shimmer.
VM_REGION_SHORT | 1;0 | Check memory permissions without counting resident pages during storage reads and Metal buffer creation. |
DSTORAGE_CHECK | 1;0 | Check storage read destinations before copying. | Enabled by default to protect the streaming worker.
BCPACK_FAST | wide;check;0 | Decode packed textures in larger blocks. | Use wide for the block decoder, check to compare its results, or 0 for the original decoder.
DSTORAGE_REREAD | 1;0 | Retry a compressed file read once if the first attempt fails to decompress. |
DSTORAGE_LIMIT | 1;0 | Reduce the time spent checking memory during streaming. | Checks every section of the destination. Older Wine builds use the regular query.
UAV_SIZE_LEVEL0 | list of programs | Mends the size of a texture that these programs ask for. |
SPILL_SHADERS | 1;0 | Keeps programs that are not needed yet on the disk. For Macs with little memory. |
SHADER_HASH_PIN | 16 digits | Pin shader identity while compiling a diagnostic build. | Build time only. Changing this at launch has no effect.
FRAME_HZ | number | Override the timing interval when measuring frame delivery in a diagnostic build. | Tests only. Does not change the game setting.
METAL_INDIRECT_ZEROS | 1;0 | Clear the count for an indirect draw when its backing memory has been released. | Live records keep their current values.
MIPS_BURST_AHEAD | 1;0 | Let a temporary worker prepare texture allocations once 128 uploads are pending. | Upload order stays the same. Stops under memory pressure.
METAL_HASH_MIX | 1;0 | Detect paired changes to alpha and color channels during texture updates. | Keeps the same sampling schedule.
FAULT_TRACKING | 1;0 | How changed memory is found: by write protection (1) or by comparing (0). |
METAL_VERIFY_UNTRACKED | WIDTHxHEIGHT@frames | Large pictures of this size are compared as a whole, so that text never stays old. |
METAL_VERIFY_FIRST_SCENE | 1;0 | Checks once more for the first text and signs when a scene starts. |
METAL_CPU_PICTURES | 1;0 | Small pictures the processor draws reach the GPU before they are used. |
METAL_SMALL_LOOKS | shared;<number> | Compare small CPU pictures in full and when reused. | Shared uses the usual 64 checks across all sizes. A number sets a separate small-picture budget. Zero restores sampling.
METAL_NARROW_OR | 1;0 | Mends marks for hair, leaves and glass that the M1's GPU writes to the wrong place. |
METAL_PARTIAL_UNMAP | 1;0 | A texture keeps its content when the game gives back a part of its memory. |
METAL_CLEAR_BARRIER | 1;0 | Clearing a picture is finished before something reads it. |
METAL_CLEAR_PAST_BARRIER | 1;0 | Clearing a picture is joined with the next drawing into it. Fewer steps. |
METAL_INT_CLEARS | 1;0 | Clears pictures that hold whole numbers with the right number. |
METAL_BLEND_ONES | 1;0 | Blending starts with the values the console starts with. |
METAL_BARRIER_AFTER_PIPES | list of programs | The GPU waits after these programs. It keeps the brightness steady. |
METAL_NULL_GUARD | 1;0 | Reading from nowhere gives zeros, not an error of the GPU. |
METAL_INIT_PROBE_RAYS | 1;0 | Clears a buffer that ray tracing would fill, so that no random light shows. |
WATER_FIX | 1;0 | Mends seven water programs that read memory nobody wrote. |
FOG_FIX | 1;0 | Removes old rectangles of sky in the fog while the camera turns. |
HIZ_GUARD | 1;0 | Keeps things from being hidden too early while the camera moves. |
HIZ_MARGIN | 0 to 100 percent | How much room that check leaves. |
CONSERVATIVE_HIZ | 1;0 | A careful form of the test that hides what is behind something else. |
METAL_MESH_PULL | 1;0 | Draws the game's geometry in a way that suits the M1, which has no mesh shaders. |
METAL_MESH_PULL_AHEAD | 1;0 | Prepares that geometry ahead. |
METAL_MESH_PULL_MORE | clip,linked | Two rarer kinds of geometry take the short way of VICTORY_METAL_MESH_PULL too. |
METAL_PULL_SIMD | 1;0 | A faster way to read that geometry. |
METAL_CULL_CUT | 0;1 | Tests a separate submission for the mesh visibility pass. | The daytime test still showed alternating lamps with this enabled.
GLASS_LOG | 0;1 | Reports shadow dispatches and a sample of tile counts. | Diagnostics only. The extra copy can affect timing.
LAMP_COVERAGE | 0;1 | Measures visible vehicle lights and material changes in the surface pass. | Diagnostic only. Requires blink meter level 2. Changes timing.
LAMP_PHASE | 0;1 | Reorders camera samples to check alternating lights. | Diagnostic only. Requires blink meter level 2. Off in normal play.
LAMP_MATH | 0;1;quad | Checks arithmetic on vehicle lamps. | Test 1 for exact legacy multiplication or quad for native pixel swaps. Each selects a separate shader variant.
FRAMEGEN_MIRROR | 1;0 | Tracks reflected headlights in generated pictures. | Requires glass tracking. Set to 0 to compare with cabin motion alone.
FRAMEGEN_GLASS | 1;0 | Tracks thin windshield reflections during camera motion. | Requires cabin tracking and a reliable estimate from nearby surfaces. Set to 0 to compare against world motion alone.
METAL_MESH_PULL_SCOPE | all;depth;color;except-lamps | Selects which draws use the mesh optimization. | Diagnostic. The last option uses native mesh draws for vehicle lamp surfaces.
METAL_MERGE_PASSES | 1;0 | Drawing steps into the same picture are joined. |
METAL_RR_FRAG_WAIT | 0;1;2;3 | How early a drawing step may start while the one before still runs. |
METAL_CLAMP_NO_SPLIT | 1;0 | Fewer breaks between calculations. |
METAL_SERIAL_COMPUTE | 1;0 | Calculations one after another (1) or side by side (0). |
METAL_SERIAL_NO_BARRIER | 1;0 | Fewer waits, only while calculations run one after another. |
METAL_CONCURRENT_PIPES | list of programs | The programs in this list may run side by side; all others run one after another. |
METAL_CONCURRENT_RUN | number | From this many calculations in a row on they run side by side. |
METAL_TILE16 | 1;0 | Small pictures are drawn in smaller tiles, so that all GPU cores take part. |
METAL_RT_LAZY_USAGE | 1;0 | Pictures that are only drawn into stay compressed in memory. |
METAL_MSC_FLAGS | number | Set compatibility options for Apple's Metal Shader Converter. | Use 0x48f with VICTORY_SAMPLER_SECOND_BIAS=1. A new mask requires a new Metal cache.
METAL_GROUP_SIZE | 1;0 | Tell Metal the required thread group size when building supported compute pipelines. |
METAL_NO_APP_NAP | 1;0 | Ask macOS to keep the game responsive when its window loses focus. | Applies only to this process and still allows the Mac to sleep.
METAL_PRESENT_ONE_PASS | 1;0 | Combine the game picture and interface in one display pass where supported. |
METAL_SHADOW_PAIRS | 1;0 | Share texture samples between two neighbouring pixels when softening shadows. |
METAL_SMALL_PASSES | 1;log;0 | Run selected small render passes as compute work. | Use log to count eligible passes without changing how they draw.
METAL_TILE_KINDS | 1;0;1,WIDTHxHEIGHT:colours:depth | Use 16×16 tiles for selected render passes. | Append a comma-separated list of sizes, colour target counts and a depth flag of 0 or 1 to extend the selection.
METAL_UPSCALE_WAIT | 1;0 | Wait for the picture to finish rendering before plain enlargement when MetalFX is unavailable or still starting. |
METAL_BUF_HEAP_MB | 32 to 256 | Set the size of each Metal buffer heap in megabytes. | Rounded down in steps of 32 MB.
D16S8_BIAS | 1;0 | Adjust the depth offset when Metal represents the game's 16-bit depth and stencil surfaces at higher precision. | Can affect overlapping surfaces and shadow edges.
METAL_MSC_APPLE10_FLAGS | 1;0 | The converter's settings for the newest Macs. VICTORY_METAL_MSC_FLAGS goes before it. |
MSC_STAGE_FLAGS | 1;0 | The converter's settings fit each kind of program. |
METAL_STREAM_FAST | 1;0 | Five faster ways to bring new textures to the GPU while the world loads. |
METAL_TAKE_DIRTY_BATCH | 1;0 | Changed textures are looked at together. |
METAL_DIRECT_READ | 1;0 | Reads textures where they are, without a copy. |
METAL_VIEWED_FAST | 1;0 | Passes over textures that did not change. |
METAL_DETILE_FAST | 1;0 | A faster way to unpack the console's texture order. |
METAL_BG_REFRESH | 1;0 | Looks for changed textures beside the frame, not in it. |
METAL_HOLD_RELEASE | 1;0 | Memory is given back only when the GPU is done with it. |
METAL_ASYNC_RESIDENCY | 1;0 | New memory is made known to the GPU beside the frame. |
METAL_RESIDENCY_BATCH | 1;0 | Memory is given back in groups. |
METAL_RESIDENCY_KEEP | milliseconds | Refreshes residency requests for GPU memory at the chosen interval from 100 to 60000 milliseconds. Leave unset to disable. |
METAL_WRITABLE_ALIAS | 1;0 | Lets the GPU write into the game's memory. |
METAL_BC_CASTS | 1;0 | Compressed textures can be written block by block. |
METAL_CPU_TIMES | 1;0 | Writes the processor's times to the log. |
METAL_GPU_TIMES | 1;0 | Writes the GPU's times to the log. |
METAL_QUEUE_STATS | 1;0 | Writes to the log how much is drawn and calculated. |
METAL_SEND_REPORT | 1;0 | Writes to the log how the frame's work is handed over. |
METAL_DELIVERY_LOG | 1;0 | Writes to the log how fast textures arrive. |
DSTORAGE_STATS | 1;0 | Writes to the log how fast files are read. |
F16_HOST | 1;0 | Small numbers are converted by the GPU itself. |
HOST_DAZ | 1;0 | Relies on the GPU treating tiny numbers as zero, as the console does. Shorter programs. |
FAST_MINMAX | 1;0 | Shorter programs for the smaller or larger of two numbers. |
LEGACY_MUL | plain | Multiplies the plain way. Shorter programs. |
FLOAT_EMU | plain;ftz;minmax;trig | Which of the console's special number rules are left out. |
RCP_FAST | 1;0 | A faster way to divide. |
SHADER_OPT | number | Which clean-up steps translated programs get. |
QUAD_SWAP | 1;0 | A shorter way to compare neighbouring pixels. |
HALVES_WALK | 1;0 | How programs made for 64 threads run on a GPU with 32: step by step in two halves. |
HALVES_WHOLE_WAVE | 1;0 | Programs run in two halves of 32 threads wait for each other where a step needs all 64. It mends blocks in water and far reflections. |
HALVES_WHOLE_WAVE_LDS | list of programs | The programs that share memory while they do it. |
HALVES_LOCAL | 1;0 | Lets a half answer from its own threads where it cannot matter. |
HALVES_SHARED_LDS | 1;0 | Programs run in two halves of 32 threads wait for each other where they share memory. |
HALVES_EXCHANGE | 1;0 | The two halves hand values to each other. |
HALVES_LDS_ROUNDS | 1;0 | The two halves wait for each other in loops. |
HALVES_GROUP_SKIP | 1;0 | Skips parts of a program that no thread needs. |
HALVES_FAST_FIRST | 1;0 | Tries the short translation of a program first. |
HALVES_EXACT_FIRST | 1;0 | Tries the exact translation of a program before a rough one. |
HALVES_SITE_SLOTS | 1;0;all;list of programs | Give selected shader branches their own temporary storage to avoid an extra wait. | Use 1 for two shadow shaders or a list to select individual programs.
HALVES_ORDER | 1;0 | Keep reads and writes in order when a 64-lane group runs in two halves. | The extra waits can cost GPU time.
HALVES_LDS_ORDER | 1;0;list of programs | Synchronize reads and writes to shared memory in a split group. | A list limits extra waits to the selected programs.
HALVES_WALK_COPIES | 1;0;all;list of programs | Let both halves participate when a shader briefly moves and restores its working values. | Requires VICTORY_HALVES_WALK=1. Leaving this unset allows every verified case.
LANE_PAIRS | 1;0;all;list of programs | Try processing two console lanes in each GPU thread. | Experimental. Unsupported shaders retain their usual translation.
SHADOW_TILE_WAVES | 1;0 | Use both halves of a group when finding the depth range of a sun shadow. | Applies to two matching shaders on 32-lane hardware.
GATHER_CLAMP | 1;0 | Programs that read four neighbouring pixels do not read past a texture's edge. |
MED3_NAN | 1;0 | Match the console's handling of invalid numbers and signed zero when finding the middle of three values. | Requires VICTORY_FAST_MINMAX=1.
BARRIER_PAIRS | 1;0 | Combine two waits when no shared data is touched between them. |
CLASS_BITS | 1;0 | Identify special floating-point values with a shorter integer comparison. |
CUBE_ARRAYS | 1;0 | Read the light shapes of distant lamps from the correct cube textures. | Check distant lamps at night when comparing this setting.
DECIDED_SELECTS | 1;0;all;list of programs | Reuse the path a branch took when it already determines the answer. |
DXIL_FAST_MATH | 1;full;0 | Let the shader compiler simplify more floating-point calculations. | Experimental. Can change the picture.
F16_NEAREST | 1;0 | Round half-precision values to nearest, with ties to even, when the shader asks for it. | Requires VICTORY_F16_HOST=1.
FAR_TREES_FENCE | 1;0 | Wait for both halves of the group to count distant trees before finishing the batch. |
FIRST_ACTIVE_LANE | 1;0 | Read the first lane still enabled by the game's mask in 32-lane compute shaders. |
FIRST_CASCADE | 1;0 | Stop searching sun-shadow regions after finding the first match. |
FLOAT_CONTRACT | 1;0;all;list of programs | Let selected compute shaders combine a multiply and an addition into one operation. | Rounding can change. Use 1 for a small selection.
FLOAT_LOOSE | 1;0;all;list of programs | Allow selected compute shaders to combine operations and change the sign of zero. | Experimental. May change lighting.
GUARD_CHAINS | 1;0 | Reuse a decision that an earlier shader branch has already made. |
LAST_STEP | 1;0 | Reuse a loop result at the start of the next iteration. |
LDS_BOUNDS | 1;0 | Skip a shared-memory bounds check only when every thread is known to stay in range. |
LEGACY_ZERO | 1;0 | Preserve zero in legacy lighting calculations that involve infinite values. | Works with VICTORY_LEGACY_MUL=plain.
LOOP_CONSTANTS | 1;0;list of programs | Share repeated constant reads across a compute group. | Excludes shaders built without bounds checks.
LOW_OR | 1;0 | Simplify addresses of nearby buffer values when their alignment is known. |
NORM_PRODUCTS | 1;0 | Convert normalized buffer values with two multiplications. |
NUMBER_CHAINS | 1;0 | Replace long runs of comparisons against fixed numbers with a table lookup. |
OWN_LAMPS | 1;0 | Let each shader lane process only its own lights, in their original order. |
QUAD_SLOPES | 1;0 | Use the GPU's texture gradients in selected pixel shaders. | Can change fine detail on roads, buildings and vehicles.
ROOT_POWERS | 1;0 | Use a shorter calculation for a specific power in lighting shaders. | May change rounding.
SHADER_F16_CONST | 1;0 | Use the game's intended half-precision constants in lighting and other shaders. | Can change the brightness of some surfaces.
SRV_GVN | 1;0 | Reuse a buffer read when only unrelated group memory changed. |
TYPED_FUSE | 1;0 | Share checks and stride lookups between related buffer reads. |
TYPED_INTEGER | 1;0 | Read typed buffers through integer operations on Metal. | Experimental.
MSC_COMPUTE_UNORM | 1;0 | Broken numbers written into textures become 0, as on the console. | It goes with VICTORY_MSC_STAGE_FLAGS=1.
DESCRIPTOR_AS_DATA | 1;0 | Lets programs treat a reference as plain numbers, as some of the game's do. |
VIEW_SHAPE_PADDING | number | Compares references without their unused parts. |
VIEW_INLINE | all;1 | References are written in full where they are used. |
SLOT_STEPS | batch;verify | Changed references are worked through in groups. |
HEAP_LOCKS | 1;0 | More, smaller locks, so that threads wait less for each other. |
HEAP_SYNC_FAST | 1;0 | A faster way to keep the game's references up to date. |
HEAP_SYNC_THREADS | number | How many threads do that. |
HEAP_SYNC_CALLER | 1;0 | The thread that sends work to the graphics chip does its own share of the preparation, and does not wait for helpers that have not begun. |
HEAP_SYNC_CACHE | thread2;thread;1;0 | Remembers what the game's references were made into, so that they are not made again. thread2 remembers it for each thread and is the fastest. |
HEAP_SYNC_RECORDS | 1;0 | Keeps unrelated graphics descriptors cached when a resource is released. | Experimental. Requires VICTORY_HEAP_SYNC_CACHE=thread2. If a worker misses an update it discards its entire cache.
HEAP_SYNC_TYPED | 1;0 | Remembers one more kind of reference. | It goes with VICTORY_HEAP_SYNC_CACHE=thread2.
SLOT_COUNT_LOCAL | 1;0 | Each thread keeps its own counters, so that threads do not wait for each other. |
CENSUS_FAST | 1;0 | A faster count of what is in use. |
CENSUS_BATCH | 1;0 | Does that count in groups. |
MIRROR_PUT_OFF | 1;0 | Leaves small updates to the next step that needs them. |
MIRROR_VIEW_NOLOCK | 1;0 | New memory is taken up without stopping other threads. |
BUILDING_SHORT | 1;0 | Long work is done in pieces, so that others can go between. |
RELEASE_TOGETHER | 1;0 | Memory the game gives back in one go is taken back in one go. |
BUILDING_HOLDER_FIRST | 1;0 | A slower thread that the others wait for goes first until it is done. |
FRAME_WAIT_DIRECT | 1;0 | A frame that is late keeps its processor core, and one that is on time wakes without delay. |
PAIR_LATE_NULL | 1;0 | Memory is forgotten only when the GPU is done with it. |
PAID_BEFORE_UNMAP | 1;0 | The game gets memory back only after the last write to it is done. |
LIST_UPLOAD_WARM | 1 to 768 | Prepares memory in the menus, so that the first minutes are smoother. |
SHADOW_TYPED_EVICT | frames | Copies that have not been used for this many frames are given up. |
SHADOW_TYPED_REFILL | 1;0 | Such a copy is filled again when it is needed. |
TEXTURE_BACK | list of sizes | Pictures of these sizes are copied back to the game after the GPU made them. |
PLACED_TWIN | 1;0 | Finds a picture again under its other description. |
PLACED_AT_ONCE | keep;1 | Uses the memory of a picture as soon as it is there. |
ALIAS_BUFFERS | 1;0 | The GPU works in the game's own memory, not in a copy. |
BATCH_CLAMPS | 1;hoist;0 | Checks of the GPU's own draw lists are done together. |
COPY_ORDER | split | Work is split where a copy has to be finished first. |
VETTED_PAGES | 1;0 | Remembers which memory was already checked. |
WATCH_RUNS | 1;0 | Asks for whole stretches of memory at once. |
GUARD_LOOKUP | 1;0 | A shorter way through a search the game does very often. |
NULL_PAGE | 1;0 | Reading from address zero gives zeros, as on the console. |
PATCH_AMD | wait | Replaces the wait instructions of the console's processor. |
PATCH_MASKED | all;address | Replaces instructions that stop Rosetta. |
MWAITX_WAKE | 1;0 | Waiting threads sleep until the GPU is done and do not keep asking. |
MWAITX_US | microseconds | How long such a sleep may last. |
NATIVE_CLEAR_LOOPS | 1;0 | Clears memory with the processor's own fast way. |
NATIVE_SSE4A | 1;0 | Replaces instructions that only AMD processors have. |
ASYNC_SUBMIT | 1;0 | A part of the older way over D3DMetal. It does nothing on this build. |
ASYNC_PREWARM | 1;0 | A part of the older way over D3DMetal. It does nothing on this build. |
ASYNC_HEAP_SYNC | 1;0 | A part of the older way over D3DMetal. It does nothing on this build. |
ASYNC_SIGNALS | 1;0 | A part of the older way over D3DMetal. It does nothing on this build. |
ASYNC_SETTLE_ALL | 1;0 | A part of the older way over D3DMetal. It does nothing on this build. |
GPU | metal | How the game's graphics reach the GPU: with the layer's own Metal part. |
HELPER_DXC | path | A shader compiler the layer uses for its own small programs. |
DATA_DIR | - | The folder with your saves. The launcher sets it. |
GAME_DIR | - | Choose the folder containing your copy of the game in Launch options. |
PLAYER_OPTIONS | - | Whether the package reads its own small file with the picture size. The launcher sets the size itself. |
SET | - | Takes a prepared list of switches from the package. The launcher has profiles for that. |
METAL_DLL | - | Where the Metal part of the layer is. The package sets it. |
MSC_LIB | - | Where Apple's shader converter is. The package sets it. |
CACHE_DIR | - | Where translated programs are kept. The package sets it. |
METAL_CACHE | - | Where finished Metal programs are kept. The package sets it. |
BCPACK_TABLES | - | Local table file for packed textures. Select it in Launch options. |
PILOT | - | Steers the game by itself in tests. It never belongs in a normal game. |
KEYS_FROM_WORLD | 1;0 | Counts the times in VICTORY_KEYS from the moment the world is there. |
LOW_GUARDS | 1;0 | Keeps the lowest addresses protected. |
XMEM_CONSOLE_STATUS | 1;0 | The game is told the console's memory size, not the Mac's. |
XMEM_TITLE_USED | megabytes | The game is told that it uses this much memory. |
TEXTURE_WORKERS | number | How many threads prepare textures. |
TEXTURE_ONCE_PER_FRAME | 1;0 | Looks at each texture at most once a frame. |
RELOOK_MS | milliseconds | How long at most until missing memory is looked for again. |
METAL_UPLOAD_BUDGET_MB | megabytes | How much texture memory is looked at in one frame at most. The rest waits. |
METAL_KEEP_HEAPS | tex,rt,buf | How many empty blocks of memory are kept in reserve. |
CONFIG | path | A file with the layer's settings. The launcher does not use one. |
ALLOC | system | Uses the system's memory manager, not the layer's faster one. |
HEAP_TABLES_LAZY | 1;0 | Allocate memory for graphics descriptor tables as their entries are used. |
XMEM_BATCH | 1;check;0 | Group eligible Metal memory mappings into small batches. | Use check to verify the resulting memory mappings.
XMEM_RESERVATIONS | 1;0 | Remove stale memory reservation records while keeping those the system could not release. |
MARKS_CHECKED | 1;0 | Check that the destination still exists before writing a GPU completion marker. |
ONE_TIME_DRAWS | 1;0 | Give one-time draws more time to wait for their graphics pipelines. | Helps keep them visible during a first run but can add a pause.
SHORT_FIRST | 1;count;0 | Give small graphics pipelines an earlier turn while draws are waiting. | Use count to measure wait times without changing the order.
""".strip().splitlines():
    cells = [c.strip() for c in (line + " ").split(" | ")] + [""]
    if len(cells) < 4:
        cells[2:] = [cells[2].rstrip(" |"), ""]
    WORDS["VICTORY_" + cells[0]] = (cells[2].rstrip(" |"), [] if cells[1] == "-" else cells[1].split(";"), cells[3].rstrip(" |"))

# docs/PLAYBOOK.md, section 2. name: (value it was refuted with, or "" for the switch as a whole, the result)
# The source no longer reads the others of that section.
REFUTED = {
    "VICTORY_HEAP_SYNC_PAR_MIN": ("", "Slower: the wait it should shorten doubled in two drives."),
    "VICTORY_MERGE_DRAWS": ("", "No gain: without it the GPU was 2 to 3 ms faster."),
    "VICTORY_HOT_OPEN": ("2", "2 made uploads and the slowest frames worse."),
    "VICTORY_LOOP_CONSTANTS": ("", "No effect: 0.1 ms, within the noise."),
    "VICTORY_METAL_CLEAR_PAST_PASS": ("", "No effect: nothing was gained by waiting."),
    "VICTORY_XMEM_UNMAP_PLACEHOLDER": ("", "It was not the cause of the memory leak it was made for."),
    "VICTORY_FLOAT_EMU": ("ftz,minmax", "ftz,minmax brought less than the threshold and one failure; plain is in use."),
    "VICTORY_LOD_SCALE": ("1.3", "1.3 was not visible in the game and cost 0.3 ms."),
    "VICTORY_VEHICLE_LOD_BIAS": ("0.5", "0.5 was not visible in the game."),
    "VICTORY_FRAMEGEN": ("metalfx", "metalfx works, but costs 3.7 ms a picture instead of about 0.9 and looks worse than mvfg."),
    "VICTORY_METAL_RR_FRAG_WAIT": ("", "Neutral in play. It stays in the profile together with CLAMP_NO_SPLIT."),
    "VICTORY_METAL_CLAMP_NO_SPLIT": ("", "Neutral in play. It stays in the profile together with RR_FRAG_WAIT."),
}


def files():
    for folder in ("crates", "apps", "tools/macos"):
        for path in sorted((ROOT / folder).rglob("*")):
            rel = path.relative_to(ROOT).as_posix()
            if path.suffix in (".rs", ".sh", ".m", ".c", ".h", ".py") and path.is_file() and "/zverdvd/" not in rel and "/target/" not in rel:
                yield rel, path.read_text(errors="replace")


def installed():
    """The environment the installed package gives the game: its own dry run, with a home that does not exist."""
    home = tempfile.gettempdir() + "/victory-no-home"
    run = subprocess.run(
        ["/bin/sh", "-c", '. ./tools/macos/zver-r7.sh; env | grep "^VICTORY_" | cut -d= -f1 | sort; echo ==; export FORJA_TAG=r7 FORJAVI_DRY_RUN=1 '
         'FORJAVI_NO_BUILD=1 ZV_REBUILD=0; exec ./tools/macos/forjavi-play.sh recomendado "Z:\\\\game.exe" series-s'],
        cwd=PACKAGE, capture_output=True, text=True,
        env={"HOME": home, "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "VICTORY_PLAYER_OPTIONS": "0", "LANG": "en_US.UTF-8"})
    profile, _, rest = run.stdout.partition("==\n")
    values = {}
    for line in rest.splitlines():
        m = re.match(r"\s*(?:export )?(VICTORY_[A-Z0-9_]+)=(.*)$", line)
        if m:
            values[m[1]] = m[2].strip().strip("'\"")
    if len(values) < 100:
        sys.exit(f"the dry run gave only {len(values)} switches:\n{run.stdout[-1500:]}\n{run.stderr[-1500:]}")
    return values, set(profile.split())


def clean(text):
    text = re.sub(r"\[(`[^`]*`)\](\([^)]*\))?", r"\1", text)
    text = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", text)
    text = re.sub(r"\s+", " ", text.replace("\\|", "|").replace("`", "")).strip()
    return text


def sentences(text):
    # Not after "e.g.", a single letter or a number's point.
    return [s.strip() for s in re.split(r"(?<=[a-z0-9)\"%][.;])\s+(?=[A-Z0-9\"(])", text) if s.strip()]


LEAD = re.compile(r"^(Off by default|Unset by default|Not set by default)\b.*?[.](?:\s+|$)")


def shorten(text, most=300):
    """The first sentences that say what it does: without the lead on its default."""
    text = clean(text)
    lead = LEAD.match(text)
    if lead and len(text) > lead.end() + 20:
        text = text[lead.end():]
    out = ""
    for s in sentences(text):
        if out and len(out) + len(s) > most:
            break
        out = f"{out} {s}".strip()
        if len(out) > 170:
            break
    if len(out) > most + 120:
        out = out[:most].rsplit(" ", 1)[0] + " …"
    out = out.rstrip(";,")
    if out and out[-1] not in ".!?…":
        out += "."
    return out[:1].upper() + out[1:]


def from_docs():
    """Table rows of docs/macos.md: | `VICTORY_X=<n>`, `VICTORY_Y=1` | text |"""
    found = {}
    for line in (ROOT / "docs/macos.md").read_text().splitlines():
        m = re.match(r"^\| (`VICTORY_.*?) \| (.*?)( \|)?$", line)
        if not m:
            continue
        head = m[1].replace("\\|", "|")
        for name in dict.fromkeys(NAME.findall(head)):
            values = [v for v in re.findall(re.escape(name) + r"=([^`]*)`", head)]
            also = re.findall(r"`=([^`]+)`", head)
            old = found.get(name)
            if old:  # A second row for the same name: another of its values.
                old[1].extend(values + also)
            else:
                found[name] = [m[2], values + also]
    return found


def tidy(text):
    """A comment without its addresses for programmers."""
    text = re.sub(r"\[(derive|cfg|cfg_attr|test|path|ignore)\b[^\]]*\]\.?", "", text)
    text = re.sub(r"\s*\((?:[^()]|\([^()]*\))*(?:::|VICTORY_|notes/|\.rs|\.hlsl)(?:[^()]|\([^()]*\))*\)", "", text)
    text = re.sub(r"^(Hand port of|From) [^:.]{3,120}:\s*|\s*\(#\d+[^)]*\)|\s*From notmytempo[^.]*\.", "", text)
    text = re.sub(r"^(mac(OS port)?|From [^:]{3,60}|Mac \([^)]*\))\s*:\s*", "", text, flags=re.I)
    return re.sub(r"\s+([,.;:])", r"\1", re.sub(r"\s+", " ", text)).strip()


COMMENT = re.compile(r"^\s*(///|//!|//|#)\s?(.*)$")


def from_comments(name, places, texts):
    """The comment that explains the name best: one that starts a sentence with it."""
    best = None
    for rel, number in places:
        lines = texts[rel]
        m = COMMENT.match(lines[number])
        if not m:
            continue
        first = number
        while first > 0 and COMMENT.match(lines[first - 1]) and COMMENT.match(lines[first - 1])[2].strip():
            first -= 1
        last = number
        while last + 1 < len(lines) and COMMENT.match(lines[last + 1]) and COMMENT.match(lines[last + 1])[2].strip():
            last += 1
        block = clean(" ".join(COMMENT.match(l)[2] for l in lines[first:last + 1]))
        at = block.find(name)
        if at < 0:
            continue
        start = max(block.rfind(". ", 0, at) + 2, 0) if block.rfind(". ", 0, at) >= 0 else 0
        rest = block[start:]
        m = re.match(r"^(?:mac(?:OS port)?: ?)?\(?" + name + r"(?:=(?:<[^>]*>|\"[^\"]*\"|[^\s:,;)]*))?(?:,? or =?[^\s:,;)]+)?\)?\s*(?:\([^)]*\))?\s*[:,]?\s*", rest)
        value = re.match(r".*?" + name + r"=(<[^>]*>|[^\s:,;)\]]+)", rest)
        text, score = (rest[m.end():], 3) if m else (rest, 1)
        if len(text) < 25:
            continue
        if "/tests/" in rel or "test" in rel.rsplit("/", 1)[-1]:
            score -= 2
        found = (score, -number, text, [value[1].rstrip(".")] if value else [])
        if best is None or found[0] > best[0]:
            best = found
    return (best[2], best[3]) if best else None


def stands_alone(text):
    """Whether a comment can be read without what stands around it. If not, the switch shows its place instead."""
    text = clean(text)
    return bool(re.match(r"[A-Za-z0-9]", text)) and not re.match(
        r"(So|Only|And|Also|With|Without|Neither|Whether|Which|Is|Its|It|Their|They|These|This|There|Since|Either|Else|Ones?|Has|Have|Had|See|Exact|Changes|Per|Read once|Decides|That|How Cmd|On unless|As|Counts?|Under|The rule|The value|A pass of ours)\b", text, re.I) and not re.match(r"['_,;)-]|s rule|\d", text) and "[test]" not in text


# Read by the tests, the bench, the replay and the profiler alone, or of use only with them.
LAB = re.compile(r"_CHILD$|^VICTORY_(PROFILE|RECORD|STACKS|XMA_(?!LEAN$)|WIDE_|REF_|PAIRS|PC_DXC|P10|P20|INFLATE_|MESH_PROBE|METAL_SEQUENCE|METAL_SPLIT_FNV|METAL_LABELS|"
                 r"METAL_PAD$|METAL_SPY|SAVE_|RELAUNCHED_FROM|METAL_ARCHIVE_FAIL|METAL_DIRTY_WHY|METAL_ERROR_DETAIL|METAL_GPU_BY_PASS|METAL_UPLOAD_REPEATS|METAL_CPU_WRITES|"
                 r"METAL_BOX|MEMORY_KINDS|HOT_PAGES|PHYSICAL_RUNS|MIRROR_COVER|WHOLE_CHANGED|PEEK|PRESENT_TARGET|BCPACK_CASES|COPY_MODE|CONSOLE_DXC|DXIL(?!_FAST_MATH$)|REQUIRE_MSC|FRAMEGEN_OFF|"
                 r"SHADER_SOURCE_HASH|SHADER_HASH_PIN|FRAME_HZ$|SHADER_CLEAN_TESTS|JUDGE_SEEDS|AUDIO_CAPTURE|PILOT|RENDER_SIZE_LOG|MERGE_MESH_ROWS|OPENED_FAULTS|LAMP_COVERAGE|LAMP_PHASE|LAMP_MATH|FAST_KEYS)")

TESTS = re.compile(
    r"(_LOG|_REPORT|_STATS|_TRACE|_DUMP|_PROBE|_SHOT|_SHOTS|_COUNT|_WATCH|_CAPTURE|_TIMES|_CHECK|_CHECKS|_VERIFY|_DEBUG|_AB|_BENCH|_AUDIT|_DRY_RUN|_TIMELINE|_MEMLOG|_SAVE|_FIND|_EVERY|_SPLIT|_ONLY|_CENSUS|_REPLAY|_BREAKPOINTS|_DELAY_US|_WARP|_GBV|_DRED)$"
    r"|^VICTORY_(CAPTURE|TRACE|DUMP|DEBUG|D3D12|AB|REPLAY|LOG|STREAM_WATCH|TEST|PROBE|DIFF|GUEST|HELPER|DIAGNOSTICS|WINE)")
TEST_WORDS = re.compile(r"log only|diagnos|for the lab|only for (a )?test|for tests|a probe|debugging|to measure|for measuring|measurement", re.I)


def main():
    texts, places, quoted = {}, {}, {}
    for rel, text in files():
        lines = texts[rel] = text.splitlines()
        # The wire renderer reads a single formatted environment key.
        # Take the actual suffix arguments from config_of, including the
        # empty suffix that turns the overlay on. Ignore comments and tests.
        if rel == "crates/victory-gpu/src/metal/wire_overlay.rs" and 'format!("VICTORY_WIRE_OVERLAY{name}")' in text:
            start = next(i for i, line in enumerate(lines) if line.startswith("fn config_of("))
            for number in range(start + 1, len(lines)):
                line = lines[number]
                if line == "}":
                    break
                for suffix in re.findall(r'\b(?:of|number|unless_0)\("(_[A-Z0-9_]+|)"\)', line.split("//", 1)[0]):
                    name = "VICTORY_WIRE_OVERLAY" + suffix
                    places.setdefault(name, []).append((rel, number))
                    quoted.setdefault(name, []).append((rel, number))
        for number, line in enumerate(lines):
            for name in NAME.findall(line):
                places.setdefault(name, []).append((rel, number))
                # The translator reports pass names here, including four with
                # no runtime switch. Only the actual readers belong in the list.
                if rel == "crates/victory-shader/src/emit/switched.rs":
                    continue
                # Read: a string of exactly the name in code, or a shell expansion.
                if not COMMENT.match(line) or rel.endswith(".sh") and not line.lstrip().startswith("#"):
                    if re.search(r'"' + name + r'"', line) or rel.endswith((".sh", ".py")) and re.search(r"\$\{?" + name + r"\b", line):
                        quoted.setdefault(name, []).append((rel, number))
    values, profile = installed()
    docs = from_docs()
    catalogue = {f["name"]: f for f in json.loads((ROOT / "tools/macos/zverdvd/flags.json").read_text())["flags"]}
    strange = [n for n in list(REFUTED) + list(WORDS) if n not in quoted]
    if strange:
        sys.exit(f"the source does not read {strange}")
    playbook = (ROOT / "docs/PLAYBOOK.md").read_text().split("\n## 2.")[1].split("\n## 3.")[0]

    out, unread = [], []
    for name in sorted(places):
        reads = [p for p in quoted.get(name, []) if "/tests/" not in p[0]]
        if not reads:
            unread.append(name)
            continue
        what, accepted, source = "", [], ""
        if name in docs:
            what, accepted, source = shorten(docs[name][0]), docs[name][1], "docs"
        else:
            comment = from_comments(name, places[name], texts)
            text = tidy(comment[0]) if comment else ""
            if len(text) > 24 and stands_alone(text):
                what, accepted, source = shorten(text), comment[1], "comment"
            elif name in catalogue:
                what, source = shorten(catalogue[name]["en-GB"]["what"]), "catalogue"
        choices = [v["value"] for v in catalogue.get(name, {}).get("values", []) if v["value"]]
        if name in catalogue and catalogue[name]["type"] == "bool":
            choices = ["1", "0"]
        accepted = list(dict.fromkeys(clean(a) for a in accepted if a))
        raw = docs[name][0] if name in docs else what
        note = ""
        if name in WORDS:
            words = WORDS[name]
            what, source = words[0], "words"
            if words[1] is not None:
                accepted = words[1]
            note = words[2]
        # The historical catalogue has just the older Metal mask. Show
        # both valid presets, including the one for the second sampler bias.
        if name == "VICTORY_METAL_MSC_FLAGS":
            choices = list(dict.fromkeys(choices + ["0x487", "0x48f"]))
        if not choices and accepted in (["1"], ["0"], ["1", "0"], ["0", "1"]):
            choices = ["1", "0"]
        elif not choices and accepted and all(re.fullmatch(r"[a-z0-9.]+", a) for a in accepted) and len(accepted) > 1:
            choices = accepted
        value = values.get(name)
        if value is not None:
            state = "used"
        elif TESTS.search(name) or LAB.search(name) or name not in WORDS and TEST_WORDS.search(raw):
            state = "tests"
        else:
            state = "open"
        if name in REFUTED:
            tried, result = REFUTED[name]
            short = {"VICTORY_FRAMEGEN": "frame interpolation"}.get(name) or name.removeprefix("VICTORY_").removeprefix("METAL_")
            if short not in playbook and name not in playbook:
                sys.exit(f"{name} is not in the playbook's section 2 any more")
            note = f"{note} {result}".strip()
            if not tried and state != "used":
                state = "refuted"
        entry = {"name": name, "what": what, "state": state}
        if source == "comment":  # The programmer's own words: the page says so.
            entry["quoted"] = True
        if accepted:
            entry["values"] = [a.replace("<", "").replace(">", "") if a.startswith("<") else a for a in accepted]
        if choices:
            entry["choices"] = choices
        if value is not None:
            entry["installed"] = "" if name in KEPT else value.replace(str(PACKAGE), "…")
        if note:
            entry["note"] = note
        if name in KEPT:
            entry["kept"] = True
        entry["where"] = f"{reads[0][0]}:{reads[0][1] + 1}"
        entry["_source"] = source
        out.append(entry)
    missing = [n for n in values if n not in {e["name"] for e in out}]
    report = {s: sum(e["state"] == s for e in out) for s in ("used", "open", "tests", "refuted")}
    print(f"{len(out)} switches: {report}; without a text {sum(not e['what'] for e in out)}; not read {len(unread)}; in the environment but not read: {missing}")
    if os.environ.get("REVIEW"):
        for e in out:
            print(f"[{e['state']}|{e['_source']}] {e['name']} ({', '.join(e.get('values', []))}) = {e.get('installed')}\n      {e['what'] or e['where']}")
        print("not read:", " ".join(unread))
    for e in out:
        del e["_source"]
    OUT.write_text("[\n" + ",\n".join(json.dumps(e, ensure_ascii=False) for e in out) + "\n]\n")


main()
