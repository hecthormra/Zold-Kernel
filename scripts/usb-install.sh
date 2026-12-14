#!/bin/sh
# Grava o Zold-Kernel em um pendrive para boot real em hardware.
#
# Duas opcoes:
#   1. zold-loader.img  (default)  - imagem de disco com MBR + stage 2.
#                                    Boot em BIOS legado. Mais simples e
#                                    confiavel em hardware antigo.
#   2. zold.iso           (--iso)  - ISO hybrido BIOS+UEFI (isohybrid).
#                                    Boot em BIOS legado e UEFI.
#
# Uso:
#   sudo ./scripts/usb-install.sh /dev/sdX        # zold-loader (BIOS)
#   sudo ./scripts/usb-install.sh --iso /dev/sdX  # ISO hybrido (BIOS+UEFI)
#
# ATENCAO: TODOS OS DADOS DO PENDRIVE SERAO APAGADOS.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)

USE_ISO=0
DEV=""

for arg in "$@"; do
    case $arg in
        --iso) USE_ISO=1 ;;
        --help|-h)
            echo "uso: $0 [--iso] <dispositivo-do-pendrive>"
            echo "exemplo: $0 /dev/sdb"
            echo "exemplo: $0 --iso /dev/sdb"
            exit 0 ;;
        *)
            if [ -z "$DEV" ]; then DEV="$arg"; fi ;;
    esac
done

if [ -z "$DEV" ]; then
    echo "uso: $0 [--iso] <dispositivo-do-pendrive>" >&2
    exit 2
fi

if [ ! -b "$DEV" ]; then
    echo "erro: '$DEV' nao e um dispositivo de bloco" >&2
    exit 2
fi

if [ "$USE_ISO" -eq 1 ]; then
    IMG="$ROOT/build/zold.iso"
    MODE="ISO hybrido (BIOS + UEFI)"
else
    IMG="$ROOT/build/zold-loader.img"
    MODE="zold-loader (BIOS MBR)"
fi

if [ ! -f "$IMG" ]; then
    echo "Imagem nao encontrada. Construindo..."
    if [ "$USE_ISO" -eq 1 ]; then
        "$ROOT/scripts/iso-hybrid.sh"
    else
        "$ROOT/scripts/loader-build.sh"
    fi
fi

echo "=============================================="
echo "  ATENCAO: TODOS OS DADOS DE $DEV SERAO APAGADOS"
echo "  Modo: $MODE"
echo "=============================================="
echo ""
read -p "Confirme digitando o nome do dispositivo ($DEV): " confirm
if [ "$confirm" != "$DEV" ]; then
    echo "confirmacao invalida. Abortando." >&2
    exit 1
fi

echo ""
echo "Desmontando particoes de $DEV (se houver)..."
for part in $(lsblk -n -o NAME "$DEV" 2>/dev/null | tail -n +2); do
    umount "/dev/$part" 2>/dev/null || true
done

echo "Gravando $IMG em $DEV..."
dd if="$IMG" of="$DEV" bs=4M status=progress conv=fsync

echo ""
echo "Sincronizando cache de disco..."
sync

echo ""
echo "=============================================="
echo "  Pendrive gravado com sucesso em $DEV"
echo "=============================================="
echo ""
echo "Para bootar:"
echo "  1. Reinicie a maquina e entre no BIOS/UEFI (F2, F12, Del, Esc, etc.)"
echo "  2. Selecione o pendrive como dispositivo de boot"
echo ""
echo "O kernel deve exibir:"
echo "  [boot] stage 1 alive ... stage 4 alive"
echo "  zold>  (prompt do shell)"
echo ""
echo "Se usar modo BIOS (zold-loader.img):"
echo "  O bootloader carrega o kernel e initramfs direto do pendrive."
echo ""
echo "Se usar modo hybrido (zold.iso):"
echo "  BIOS legado: GRUB via El Torito"
echo "  UEFI: zold-loader-efi via ESP FAT16"
