"""camera.py <picture> [file with a code]

Writes what the camera of the emulator sees: the code as a QR code, or nothing.
Expects Python 3.12 with segno 1.6 and pillow 13.
"""
import io
import sys

import segno
from PIL import Image

if len(sys.argv) < 2 or sys.argv[1] in ("-h", "--help"):
    sys.exit(__doc__)

seen = Image.new("RGB", (640, 480), "white")
if len(sys.argv) > 2:
    with open(sys.argv[2]) as file:
        code = segno.make(file.read().strip() + "\natlas", error="m", micro=False)
    drawn = io.BytesIO()
    code.save(drawn, kind="png", scale=8, border=4)
    seen.paste(Image.open(drawn).convert("RGB").resize((230, 230), Image.NEAREST), (130, 125))
seen.save(sys.argv[1])
