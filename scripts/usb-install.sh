#!/bin/sh
# Grava o Zold-Kernel hybrid ISO em um pendrive para boot real (BIOS + UEFI).
#
# Uso:
#   sudo ./scripts/usb-install.sh /dev/sdX
#
# Substitua /dev/sdX pelo dispositivo do seu pendrive (ex.: /dev/sdb).
# ATENCAO: TODOS OS DADOS DO PENDRIVE SERAO APAGADOS.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
ISO="$ROOT/build/zold.iso"

if [ $# -lt 1 ]; then
    echo "uso: $0 <dispositivo-do-pendrive>" >&2
    echo "exemplo: $0 /dev/sdb" >&2
    exit 2
fi

DEV="$1"

if [ ! -b "$DEV" ]; then
    echo "erro: '$DEV' nao e um dispositivo de bloco" >&2
    exit 2
fi

if [ ! -f "$ISO" ]; then
    echo "ISO nao encontrado. Construindo..."
    "$ROOT/scripts/iso-hybrid.sh"
fi

echo "=============================================="
echo "  ATENCAO: TODOS OS DADOS DE $DEV SERAO APAGADOS"
echo "=============================================="
echo ""
read -p "Confirme digitando o nome do dispositivo ($DEV): " confirm
if [ "$confirm" != "$DEV" ]; then
    echo "confirmacao invalida. Abortando." >&2
    exit 1
fi

echo ""
echo "Desmontando partições do $DEV (se houver)..."
for part in $(lsblk -n -o NAME "$DEV" 2>/dev/null | tail -n +2); do
    umount "/dev/$part" 2>/dev/null || true
done

echo "Gravando ISO em $DEV..."
dd if="$ISO" of="$DEV" bs=4M status=progress conv=fsync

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
echo "  3. Para BIOS legado: o GRUB entra via El Torito BIOS"
echo "     Para UEFI: o firmware carrega o zold-loader-efi via ESP FAT16"
echo ""
echo "O kernel deve exibir:"
echo "  [boot] stage 1 alive ... stage 4 alive"
echo "  zold>  (prompt do shell)"
echo ""
