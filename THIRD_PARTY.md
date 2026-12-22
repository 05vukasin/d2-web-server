# Third-party code

None. Everything in this repository was written for this project.

The QR encoder in `src/qr.rs` follows the public specification ISO/IEC 18004; no code was taken
from a library. The test vectors in `test/qr_vectors.txt` are the output of qrencode 4.1.1 and of
qrcode-generator 1.4.4 (the library this project used before), kept as data to test against.

"QR Code" is a registered trademark of DENSO WAVE INCORPORATED.
