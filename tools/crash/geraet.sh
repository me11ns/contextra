#!/usr/bin/env bash
# Blockgerät-Prüfstand (B-528): Abbilddatei, loop, dm, ext4. Läuft als root.
# Arbeitet ausschließlich auf selbst angelegten Abbilddateien; nimmt nie ein Blockgerät entgegen.
#
#   geraet.sh auf <basis> <nr> <uid> <gid> linear|dust|log <MiB> ext4|ext4-ohne-journal
#   geraet.sh fehler <arbeit> eio|drop|dust-an | dust-bloecke <block>…
#   geraet.sh heil|aus|ein|logende|standab|ab <arbeit>
#   geraet.sh marke <arbeit> <text>    geraet.sh stand <arbeit> <eintrag>
set -euo pipefail

SKRIPTDIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ZUSTAND_UID=0
MAX_MIB=2048

stirb() { echo "geraet: $*" >&2; exit 1; }

pruefe_name() { [[ "$1" =~ ^ctxcrash-[0-9]+$ ]] || stirb "fremder dm-Name '$1'"; }

# Basis: vorhandener, verweisfreier Ordner unter einem target/-Verzeichnis, auf echter Platte.
pruefe_basis() {
    local b="$1" typ
    [[ "$b" = /* && -d "$b" && ! -L "$b" ]] || stirb "Basis '$b' ist kein absoluter Ordner"
    [ "$(realpath -e -- "$b")" = "$b" ] || stirb "Basis '$b' enthält Verweise oder '..'"
    case "$b/" in */target/*) ;; *) stirb "Basis '$b' liegt nicht unter target/" ;; esac
    typ="$(stat -f -c %T -- "$b")"
    case "$typ" in tmpfs|ramfs) stirb "Basis liegt auf $typ" ;; esac
}

# Arbeitsordner: heißt wie das Gerät, trägt eine Zustandsdatei des Prüfstands.
pruefe_arbeit() {
    local a="$1"
    [[ -d "$a" && ! -L "$a" ]] || stirb "Arbeitsordner '$a' fehlt"
    [ "$(realpath -e -- "$a")" = "$a" ] || stirb "Arbeitsordner '$a' enthält Verweise"
    case "$a" in */target/*) ;; *) stirb "Arbeitsordner '$a' liegt nicht unter target/" ;; esac
    pruefe_name "$(basename -- "$a")"
    [[ -f "$a/zustand" && ! -L "$a/zustand" ]] || stirb "keine Zustandsdatei in '$a'"
    [ "$(stat -c %u -- "$a/zustand")" = "$ZUSTAND_UID" ] || stirb "Zustandsdatei nicht vom Prüfstand"
}

wert() { sed -n "s/^$2=//p" "$1/zustand" | head -n1; }

# Das loop-Gerät muss nachweislich auf die eigene Abbilddatei zeigen.
pruefe_loop() {
    local dev="$1" abbild="$2" ist
    [[ "$dev" =~ ^/dev/loop[0-9]+$ ]] || stirb "kein loop-Gerät: '$dev'"
    ist="$(losetup -n -O BACK-FILE "$dev" | sed 's/[[:space:]]*$//')"
    [ "$ist" = "$abbild" ] || stirb "$dev gehört nicht zu $abbild (sondern '$ist')"
}

nummer() { printf '%d:%d' "0x$(stat -c %t -- "$1")" "0x$(stat -c %T -- "$1")"; }

# Das dm-Ziel muss auf dem eigenen loop-Gerät liegen.
pruefe_dm() {
    local name="$1" dev="$2" n
    pruefe_name "$name"
    n="$(nummer "$dev")" || stirb "Gerätenummer von $dev nicht lesbar"
    [[ "$n" =~ ^[0-9]+:[0-9]+$ ]] || stirb "Gerätenummer von $dev unbrauchbar: '$n'"
    dmsetup table "$name" | grep -qw -- "$n" || stirb "dm-Ziel $name liegt nicht auf $dev"
}

lade() { # <arbeit>
    pruefe_arbeit "$1"
    A="$1"; NAME="$(basename -- "$A")"; MNT="$A/mnt"
    DEV="$(wert "$A" loop)"; ART="$(wert "$A" art)"; FS="$(wert "$A" fs)"
    ZUID="$(wert "$A" uid)"; ZGID="$(wert "$A" gid)"
}

eigenes_ziel() { pruefe_loop "$DEV" "$A/daten.img"; pruefe_dm "$NAME" "$DEV"; }

sektoren() { blockdev --getsz "$DEV"; }

tabelle() { # <tabellenzeile>: Ziel tauschen, ohne vorher auf die Platte zu spülen
    dmsetup suspend --noflush --nolockfs "$NAME"
    if ! dmsetup load "$NAME" --table "$1"; then
        dmsetup resume "$NAME"; stirb "Tabelle nicht ladbar: $1"
    fi
    dmsetup resume "$NAME"
}

haenge_ein() { # <gerät>
    local opt="nodiscard,errors=remount-ro"
    [ "$FS" = ext4 ] || opt="nodiscard,errors=continue"
    [[ -d "$MNT" && ! -L "$MNT" ]] || stirb "Einhängepunkt $MNT fehlt oder ist ein Verweis"
    ! mountpoint -q -- "$MNT" || stirb "an $MNT hängt schon etwas"
    mount -t ext4 -o "$opt" "$1" "$MNT"
    chown "$ZUID:$ZGID" "$MNT"
}

pruefe_fs() { # <gerät>: Journal einspielen und reparieren, Ausgabe bleibt im Protokoll
    local rc=0
    e2fsck -fy "$1" >>"$A/fsck.log" 2>&1 || rc=$?
    echo "fsck=$rc"
    [ "$rc" -le 2 ] || stirb "e2fsck $1: Exit $rc"
}

haenge_aus() {
    local quelle
    if mountpoint -q -- "$MNT"; then
        quelle="$(findmnt -n -o SOURCE --mountpoint "$MNT")"
        case "$quelle" in
            "/dev/mapper/$NAME") ;;
            /dev/loop*) pruefe_loop "$quelle" "$A/pruef.img" ;;
            *) stirb "an $MNT hängt fremdes '$quelle'" ;;
        esac
        umount "$MNT" || { sleep 1; umount "$MNT"; }
    fi
}

cmd_auf() {
    [ "$#" -eq 7 ] || stirb "auf: falsche Argumentzahl"
    local basis="$1" nr="$2" uid="$3" gid="$4" art="$5" mib="$6" fs="$7" a name dev log=""
    [[ "$nr" =~ ^[0-9]+$ && "$uid" =~ ^[1-9][0-9]*$ && "$gid" =~ ^[0-9]+$ && "$mib" =~ ^[0-9]+$ ]] || stirb "auf: Zahlen erwartet (uid nie 0)"
    [ "$mib" -ge 64 ] && [ "$mib" -le "$MAX_MIB" ] || stirb "auf: Größe 64..$MAX_MIB MiB"
    case "$art" in linear|dust|log) ;; *) stirb "auf: Art '$art'" ;; esac
    case "$fs" in ext4|ext4-ohne-journal) ;; *) stirb "auf: Dateisystem '$fs'" ;; esac
    pruefe_basis "$basis"
    name="ctxcrash-$nr"; a="$basis/$name"
    ! dmsetup info "$name" >/dev/null 2>&1 || stirb "dm-Ziel $name gibt es schon"
    mkdir -- "$a"            # ohne -p: ein vorhandener Ordner wird nie übernommen
    AUFBAU="$a"
    trap 'rc=$?; [ "$rc" -eq 0 ] || cmd_ab "$AUFBAU"' EXIT  # halber Aufbau wird abgeräumt, ab hier vor jedem Schritt
    printf 'art=%s\nfs=%s\nuid=%s\ngid=%s\n' "$art" "$fs" "$uid" "$gid" >"$a/zustand"
    mkdir -- "$a/mnt"
    echo "$a"
    truncate -s "${mib}M" "$a/daten.img"
    dev="$(losetup --find --show "$a/daten.img")"
    echo "loop=$dev" >>"$a/zustand"
    lade "$a"
    pruefe_loop "$dev" "$a/daten.img"
    case "$art" in
        linear) dmsetup create "$name" --table "0 $(sektoren) linear $dev 0" ;;
        dust) modprobe dm_dust; dmsetup create "$name" --table "0 $(sektoren) dust $dev 0 4096" ;;
        log)
            modprobe dm_log_writes
            truncate -s "${MAX_MIB}M" "$a/log.img"
            log="$(losetup --find --show "$a/log.img")"
            echo "logloop=$log" >>"$a/zustand"
            pruefe_loop "$log" "$a/log.img"
            dmsetup create "$name" --table "0 $(sektoren) log-writes $dev $log" ;;
    esac
    eigenes_ziel
    local extra=()
    [ "$fs" = ext4 ] || extra=(-O '^has_journal')
    mkfs.ext4 -q -b 4096 -m 0 -E nodiscard,lazy_itable_init=0,lazy_journal_init=0 "${extra[@]}" "/dev/mapper/$name"
    haenge_ein "/dev/mapper/$name"
    if [ "$art" = log ]; then sync -f "$MNT"; dmsetup message "$name" 0 mark mkfs; fi
    trap - EXIT
}

cmd_fehler() {
    lade "$1"; eigenes_ziel; shift
    local was="$1"; shift
    case "$was" in
        eio) modprobe dm_flakey; tabelle "0 $(sektoren) flakey $DEV 0 0 3600 1 error_writes" ;;
        drop) modprobe dm_flakey; tabelle "0 $(sektoren) flakey $DEV 0 0 3600 1 drop_writes" ;;
        dust-bloecke)
            [ "$ART" = dust ] || stirb "kein dust-Ziel"
            local b
            for b in "$@"; do
                [[ "$b" =~ ^[0-9]+$ ]] || stirb "Blocknummer '$b'"
                dmsetup message "$NAME" 0 addbadblock "$b" >/dev/null
            done ;;
        dust-an) [ "$ART" = dust ] || stirb "kein dust-Ziel"; dmsetup message "$NAME" 0 enable >/dev/null ;;
        *) stirb "Fehlerart '$was'" ;;
    esac
}

cmd_heil() {
    lade "$1"; eigenes_ziel
    if [ "$ART" = dust ]; then
        dmsetup message "$NAME" 0 disable >/dev/null
        dmsetup message "$NAME" 0 clearbadblocks >/dev/null
    else
        tabelle "0 $(sektoren) linear $DEV 0"
    fi
}

cmd_aus() { lade "$1"; haenge_aus; }
cmd_ein() { lade "$1"; eigenes_ziel; pruefe_fs "/dev/mapper/$NAME"; haenge_ein "/dev/mapper/$NAME"; }
cmd_marke() { lade "$1"; eigenes_ziel; [[ "$2" =~ ^[a-z0-9-]{1,64}$ ]] || stirb "Marke '$2'"; dmsetup message "$NAME" 0 mark "$2"; }

cmd_logende() { # Ziel entfernen: erst damit ist das Protokoll vollständig
    lade "$1"; haenge_aus; eigenes_ziel
    dmsetup remove --retry "$NAME"
    chmod 0644 "$A/log.img"
}

cmd_stand() { # Stand bis einschließlich Eintrag <n> (aufsteigend) herstellen und einhängen
    lade "$1"
    local n="$2" von=0 dev
    [[ "$n" =~ ^[0-9]+$ ]] || stirb "stand: Eintrag '$n'"
    [ "$ART" = log ] || stirb "stand: kein Protokoll"
    [ -f "$A/replay.img" ] || truncate -r "$A/daten.img" "$A/replay.img"
    [ ! -f "$A/replay.pos" ] || von="$(cat "$A/replay.pos")"
    [ "$n" -ge "$von" ] || stirb "stand: rückwärts ($n < $von)"
    ! mountpoint -q -- "$MNT" || stirb "stand: vorheriger Stand noch eingehängt"
    local offen
    offen=""
    [ ! -f "$A/pruef.img" ] || offen="$(losetup -n -O NAME -j "$A/pruef.img")" || stirb "stand: loop-Zuordnung nicht lesbar"
    [ -z "$offen" ] || stirb "stand: pruef.img hängt noch an $offen"
    python3 -I "$SKRIPTDIR/logwrites.py" anwenden --log "$A/log.img" --ziel "$A/replay.img" --von "$von" --bis $((n + 1))
    echo $((n + 1)) >"$A/replay.pos"
    rm -f -- "$A/pruef.img"
    cp --sparse=always -- "$A/replay.img" "$A/pruef.img"
    dev="$(losetup --find --show "$A/pruef.img")"
    pruefe_loop "$dev" "$A/pruef.img"
    pruefe_fs "$dev"
    haenge_ein "$dev"
}

loese_loops() { # <abbild>: nur Geräte, die auf genau diese eigene Datei zeigen
    local dev liste
    [ -f "$1" ] || return 0
    liste="$(losetup -n -O NAME -j "$1")" || stirb "loop-Zuordnung von $1 nicht lesbar"
    for dev in $liste; do
        pruefe_loop "$dev" "$1"
        losetup -d "$dev"
    done
}

cmd_standab() { lade "$1"; haenge_aus; loese_loops "$A/pruef.img"; }

cmd_ab() { # wiederholbar, auch nach halbem Aufbau
    [ -e "$1" ] || return 0
    if [ ! -e "$1/zustand" ]; then # Abbruch vor dem Zustand: nur leere Ordner, nie fremden Inhalt
        pruefe_name "$(basename -- "$1")"
        [[ -d "$1" && ! -L "$1" ]] && [[ "$1" == */target/* ]] || stirb "ab: '$1' ist kein Prüfstand-Ordner"
        [ ! -e "$1/mnt" ] || rmdir -- "$1/mnt"
        rmdir -- "$1"
        return 0
    fi
    lade "$1"
    haenge_aus
    if dmsetup info "$NAME" >/dev/null 2>&1; then
        eigenes_ziel
        dmsetup remove --retry "$NAME"
    fi
    loese_loops "$A/pruef.img"; loese_loops "$A/daten.img"; loese_loops "$A/log.img"
    rm -f -- "$A/daten.img" "$A/log.img" "$A/replay.img" "$A/replay.pos" "$A/pruef.img" "$A/fsck.log" "$A/zustand"
    [ ! -e "$A/mnt" ] || rmdir -- "$A/mnt"
    rmdir -- "$A"
}

main() {
    [ "$(id -u)" -eq 0 ] || stirb "braucht root"
    export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
    umask 022
    local verb="${1:-}"; shift || stirb "Verb fehlt"
    case "$verb" in
        auf|fehler|heil|aus|ein|marke|logende|stand|standab|ab) "cmd_$verb" "$@" ;;
        *) stirb "Verb '$verb'" ;;
    esac
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
