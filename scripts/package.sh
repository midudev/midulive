#!/bin/sh
# Compila, firma y empaqueta la versión de Cargo.toml para publicarla:
#
#   dist/Midulive-X.Y.Z-macos-arm64.zip   la app para Apple Silicon
#   dist/Midulive-X.Y.Z-macos-x86_64.zip  la app para Mac Intel (beta)
#   dist/Midulive-X.Y.Z-macos-*.sha256    sus sumas
#   dist/release-notes.md                       novedades desde la versión anterior
#
# Lo usa scripts/release.sh (también con --dry-run). Todo ocurre en este Mac.
#
# Firma: con un certificado «Developer ID Application» en el llavero y credenciales de
# notarytool en el perfil del llavero MIDULIVE_NOTARY_PROFILE (por defecto «midulive»,
# guardado con `xcrun notarytool store-credentials`), la app se firma con hardened
# runtime, se notariza y se grapa: abre sin avisos en cualquier Mac. Si falta algo, se
# queda con la firma de bundle.sh y release.sh no la publica.
set -eu
cd "$(dirname "$0")/.."

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ARCHS="arm64 x86_64"
NOTES=dist/release-notes.md

# Sin Client ID de Twitch la app publicada no podría iniciar sesión en Twitch.
if [ -z "${MIDULIVE_TWITCH_CLIENT_ID:-}" ] && ! grep -Eq '^MIDULIVE_TWITCH_CLIENT_ID=.+' .env.local 2>/dev/null; then
	echo "Error: falta MIDULIVE_TWITCH_CLIENT_ID (en el entorno o en .env.local)" >&2
	exit 1
fi

./scripts/check-release.sh
./scripts/bundle.sh --all

app_of() { [ "$1" = arm64 ] && echo dist/Midulive.app || echo "dist/$1/Midulive.app"; }
zip_of() { echo "dist/Midulive-$VERSION-macos-$1.zip"; }

for arch in $ARCHS; do
	[ "$(lipo -archs "$(app_of "$arch")/Contents/MacOS/midulive")" = "$arch" ] || { echo "Error: la app de $arch no es $arch" >&2; exit 1; }
	rm -f "$(zip_of "$arch")" "$(zip_of "$arch").sha256"
done

DEVID=$(security find-identity -v -p codesigning | sed -n 's/^ *[0-9]*) \([0-9A-F]\{40\}\) "Developer ID Application.*/\1/p' | head -1)
PROFILE=${MIDULIVE_NOTARY_PROFILE:-midulive}

# Firma las apps, las notariza en un solo envío (una subida y una espera; Apple da un
# ticket a cada una) y se lo grapa.
notarize() {
	bundle=dist/notary/Midulive-$VERSION
	rm -rf dist/notary
	for arch in $ARCHS; do
		app=$(app_of "$arch")
		codesign --force --options runtime --timestamp --sign "$DEVID" --entitlements resources/entitlements.plist "$app"
		codesign --verify --strict --deep "$app"
		mkdir -p "$bundle/$arch"
		ditto "$app" "$bundle/$arch/Midulive.app"
	done
	ditto -c -k --keepParent "$bundle" "$bundle.zip"
	id=$(xcrun notarytool submit "$bundle.zip" --keychain-profile "$PROFILE" --output-format json | plutil -extract id raw -o - -)
	[ -n "$id" ] || { echo "Error: no se han podido enviar las apps a notarizar" >&2; exit 1; }
	echo "Notarizando ($id)…"
	# Apple tarda minutos; un corte de red mientras se espera no pierde el envío.
	attempt=1
	while :; do
		result=$(xcrun notarytool wait "$id" --keychain-profile "$PROFILE" --output-format json || true)
		status=$(echo "$result" | plutil -extract status raw -o - - 2>/dev/null || true)
		[ -z "$status" ] || break
		[ "$attempt" -lt 5 ] || { echo "Error: no se ha podido seguir la notarización $id" >&2; exit 1; }
		attempt=$((attempt + 1))
		sleep 30
	done
	if [ "$status" != Accepted ]; then
		echo "Error: Apple no ha aceptado la notarización ($status). Su informe:" >&2
		xcrun notarytool log "$id" --keychain-profile "$PROFILE" >&2 || true
		exit 1
	fi
	for arch in $ARCHS; do
		app=$(app_of "$arch")
		xcrun stapler staple "$app"
		spctl --assess --type execute --verbose "$app"
	done
	rm -rf dist/notary
}

if [ -n "$DEVID" ] && xcrun notarytool history --keychain-profile "$PROFILE" >/dev/null 2>&1; then
	notarize
else
	echo "Aviso: sin Developer ID o sin credenciales en el perfil «$PROFILE» de notarytool la app no va notarizada." >&2
fi
for arch in $ARCHS; do
	zip=$(zip_of "$arch")
	ditto -c -k --keepParent "$(app_of "$arch")" "$zip"
	(cd dist && shasum -a 256 "$(basename "$zip")" >"$(basename "$zip").sha256")
done

# Notas: los commits desde la versión anterior, por tipo. Los de la web (scope «web»)
# no cambian la app y no salen.
PREVIOUS=$(git describe --tags --abbrev=0 --match 'v[0-9]*' --exclude "v$VERSION" HEAD 2>/dev/null || true)
RANGE=${PREVIOUS:+$PREVIOUS..}HEAD
: > "$NOTES"
section() {
	lines=$(git log --format=%s "$RANGE" | grep -E "^$1(\(|!?:)" | grep -v "^$1(web)" | sed -E 's/^[a-z]+(\([^)]*\))?!?: /- /' || true)
	[ -n "$lines" ] && printf '## %s\n\n%s\n\n' "$2" "$lines" >> "$NOTES"
	return 0
}
section feat "New"
section fix "Fixes"
section perf "Performance"
cat >>"$NOTES" <<EOF
## Install

- **Apple Silicon**: \`Midulive-$VERSION-macos-arm64.zip\`
- **Intel (beta)**: \`Midulive-$VERSION-macos-x86_64.zip\`

Unzip and move **Midulive** to Applications, or let Homebrew pick the right one:

\`\`\`sh
brew install --cask midudev/tap/midulive
\`\`\`

Requires macOS 15 or later. On macOS 14, stay on [Midulive 0.4.0](https://github.com/midudev/midulive/releases/tag/v0.4.0).

The Intel build is a **beta**: Midulive is developed on Apple Silicon, so Intel Macs get less testing. Record a test before going live and [report any problem](https://github.com/midudev/midulive/issues).
EOF

for arch in $ARCHS; do echo "Paquete: $(zip_of "$arch")"; done
echo "Notas: $NOTES"
