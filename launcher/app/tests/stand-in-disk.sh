# SPDX-License-Identifier: GPL-3.0-or-later
# Included only in the temporary build profile. A real disk with less than
# 8 GiB available would put up a modal dialog in the unattended start tests.
df() {
    [ "$#" -eq 2 ] && [ "$1" = -Pk ] && [ "$2" = "$HOME" ] || return 1
    printf '%s\n' 'Filesystem 1024-blocks Used Available Capacity Mounted on' \
        'fixture 16777216 4194304 12582912 25% /'
}
