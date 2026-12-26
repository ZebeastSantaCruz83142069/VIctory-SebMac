# VIctory-SebMac v0.1.6

R7 Visual · VIctory Launcher 1.1.9 (build 13) · Apple silicon · macOS 26 or later

## Start and update

- **Builds → Check for updates** looks for a newer public, stable release on GitHub. The first eligible tag is `v0.1.6`. The download button opens the matching Apple silicon ZIP in your browser. You can always open the release notes when an update is available.
- **Launch options → Skip the studio intro** ends the opening film after its first frame. Loading, save selection and story scenes keep their usual behavior.
- **Controls → Hide the mouse pointer** hides the pointer over the game, including when you return from another window. Controller discovery in Wine now protects the device list during concurrent access.
- Select the new runtime explicitly in **Builds**. An existing selection takes priority. See [setup](sebmac-setup.md) and [rollback](../launcher/app/README.md#upgrade-an-existing-installation).

## Graphics

- Metal measures the exposure interval once per frame. The R7 profile also changes how it stores single-channel atomic textures, records hair colours, writes mesh geometry and reuses pipeline argument layouts.
- **Effects → Reduce blur along cutscene bars** restores the previous depth workaround. It can cause glare indoors, so it starts off. The optional road filter also starts off.
- The optional shader optimization passes caused long pauses during cold starts on an M1 Max. Keep shader cleanup off for ordinary play. The updated translator may require fresh shader preparation even with the default settings.
- HDR10 remains outside this build. The upstream display changes conflict with R7’s presentation and frame generation paths, and upstream reports flicker.

## Streaming and sound

A storage read into unavailable memory can now fail without ending the worker. With the matching Wine build, a short read checks only the relevant parts of a large allocation. Older Wine builds retain the full query. The runtime checks read destinations, retires unused texture views and prioritizes fault handling. Wine also releases spatial audio streams when the application lets them go and changes how contended address waits sleep.

## Validation

See the [driving benchmarks](benchmarks-v0.1.6.md) for startup, frame pacing and storage timing. Separate launcher, shader, Wine and Metal checks cover these changes. A copied-save test used a simulated controller. The physical controller path, indoor cutscenes, night lighting, sustained audio and long sessions still need separate evaluation. An intermittent black screen before the menu remains under investigation.

[R7 settings](macos.md#r7-defaults-in-v016) · [Contributors and source revisions](../NOTICE.md#additional-adaptations-for-victory-sebmac-v016) · [Validation checklist](r7-validation.md)
