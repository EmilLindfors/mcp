#!/bin/sh
# Make a TLS certificate and key for the light.
#
#   ./make-cert.sh <directory> <name or IP address>...
#
# List every name and address that clients use for the light. The certificate is
# valid for these only and can't sign others. So a stolen key, which is readable
# in the chip's flash memory, can't be used to imitate other servers.
set -eu

if [ $# -lt 2 ]; then
    echo "usage: $0 <directory> <name or IP address>..." >&2
    exit 1
fi
dir=$1
shift
if [ -e "$dir/key.der" ]; then
    echo "$dir/key.der exists. Remove it to make a new one." >&2
    exit 1
fi

names=
for name in "$@"; do
    case $name in
    *[!0-9.]*) names="$names,DNS:$name" ;;
    *) names="$names,IP:$name" ;;
    esac
done

mkdir -p "$dir"
umask 077
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -noenc \
    -days 3650 -subj "/CN=$1" \
    -addext "basicConstraints=critical,CA:FALSE" \
    -addext "keyUsage=critical,digitalSignature" \
    -addext "extendedKeyUsage=serverAuth" \
    -addext "subjectAltName=${names#,}" \
    -keyout "$dir/key.pem" -out "$dir/cert.pem" 2>/dev/null
openssl x509 -in "$dir/cert.pem" -outform DER -out "$dir/cert.der"
openssl pkey -in "$dir/key.pem" -outform DER -out "$dir/key.der"
rm "$dir/key.pem"
chmod 644 "$dir/cert.pem"
echo "Clients need $dir/cert.pem. Keep $dir/key.der secret."
