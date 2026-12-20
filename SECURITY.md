# Security and privacy

The active development line is `main`. No stable version is supported yet.

Use [private vulnerability reporting](https://github.com/ZebeastSantaCruz83142069/VIctory-SebMac/security/advisories/new) for suspected security problems. If the private form is unavailable, open a public issue asking the maintainer for a private channel, omitting all sensitive details.

Include the affected commit, platform, expected behavior, impact and a minimal synthetic reproduction. Never send a game executable, dump, key, login, save, access token, private identifier or proprietary file. If credentials leak, revoke them immediately and contact the maintainer privately.

Run only trusted local software and review scripts before executing them. The full setup installs build tools and compiles Wine. Game execution runs native code with your account's privileges. Separate Wine prefixes isolate save paths but do not provide a security sandbox. Development signatures are ad hoc. Manifest verification detects accidental changes relative to the manifest in the same folder.
