#!/usr/bin/env bash
# Crea un release en GitHub con los dos zips de dist/.
# Uso: ./release.sh [VERSION]   (si no se pasa, usa la version de Cargo.toml)
set -euo pipefail
cd "$(dirname "$0")"

VERSION="${1:-}"
if [ -z "$VERSION" ]; then
  VERSION=$(grep '^version' Cargo.toml | head -1 | sed -E 's/version = "([^"]+)"/\1/')
fi
echo "[release] version: $VERSION"

REPO="nicodsd/CCTV_YOLO_RUST"
TAG="v$VERSION"

# Token de GitHub desde el credential manager.
TOKEN=$(printf "protocol=https\nhost=github.com\n\n" | git credential fill 2>/dev/null | sed -n 's/^password=//p')
if [ -z "$TOKEN" ]; then
  echo "[ERROR] No hay credenciales de GitHub guardadas. Hace 'git push' una vez primero."
  exit 1
fi

# 1) Compilar y empaquetar.
./package.sh

ZIP1="dist/CCTVVision-${VERSION}-win64.zip"
ZIP2="dist/CCTVVision-${VERSION}-win64-sin-ffmpeg.zip"
for f in "$ZIP1" "$ZIP2"; do
  if [ ! -f "$f" ]; then echo "[ERROR] Falta $f"; exit 1; fi
done

# 2) Tag y push.
if ! git rev-parse "$TAG" >/dev/null 2>&1; then
  git tag -a "$TAG" -m "Release $TAG"
fi
git push origin main 2>/dev/null || git push origin master 2>/dev/null || true
git push origin "$TAG"

# 3) Crear release (si ya existe, reusarlo).
REL=$(curl -s -H "Authorization: token $TOKEN" "https://api.github.com/repos/$REPO/releases/tags/$TAG")
RID=$(echo "$REL" | python -c "import sys,json; d=json.load(sys.stdin); print(d.get('id',''))" 2>/dev/null || true)
if [ -z "$RID" ]; then
  echo "$REL" > /tmp/scratchpad/rel_err.json
  NEW=$(curl -s -X POST -H "Authorization: token $TOKEN" -H "Content-Type: application/json" \
    "https://api.github.com/repos/$REPO/releases" \
    -d "{\"tag_name\":\"$TAG\",\"name\":\"$TAG\",\"body\":\"Release $TAG.\\n\\nDescargas: CCTVVision-${VERSION}-win64.zip (completo) y CCTVVision-${VERSION}-win64-sin-ffmpeg.zip (sin ffmpeg).\",\"draft\":false,\"prerelease\":false}")
  RID=$(echo "$NEW" | python -c "import sys,json; print(json.load(sys.stdin).get('id',''))")
  UPLOAD=$(echo "$NEW" | python -c "import sys,json; print(json.load(sys.stdin).get('upload_url','').split('{')[0])")
else
  UPLOAD=$(echo "$REL" | python -c "import sys,json; print(json.load(sys.stdin).get('upload_url','').split('{')[0])")
fi
echo "[release] release id: $RID"

# 4) Borrar assets con el mismo nombre (para re-subir limpio).
for name in "CCTVVision-${VERSION}-win64.zip" "CCTVVision-${VERSION}-win64-sin-ffmpeg.zip"; do
  AID=$(curl -s -H "Authorization: token $TOKEN" "https://api.github.com/repos/$REPO/releases/$RID/assets" \
    | python -c "import sys,json; ds=json.load(sys.stdin); print(next((a['id'] for a in ds if a['name']=='$name'), ''))")
  if [ -n "$AID" ]; then
    curl -s -X DELETE -H "Authorization: token $TOKEN" "https://api.github.com/repos/$REPO/releases/assets/$AID" >/dev/null
  fi
done

# 5) Subir los zips.
for f in "$ZIP1" "$ZIP2"; do
  name=$(basename "$f")
  echo "[release] subiendo $name ..."
  curl -s -X POST -H "Authorization: token $TOKEN" -H "Content-Type: application/zip" \
    --data-binary @"$f" "${UPLOAD}?name=$name" | python -c "import sys,json; d=json.load(sys.stdin); print('  ->', d.get('browser_download_url','ERROR'))"
done

echo "[release] listo: https://github.com/$REPO/releases/tag/$TAG"
