Archives that the crates used in the tests can't write, made with 7-Zip
and RAR. They hold small text files called `a.png` and `b.png`. The
password of the locked ones is `secret`.

`folders-between.7z` was made with py7zr, which lists each folder in front
of its files. Three folders hold two small images each.

`huge-16-bit.jxl` is a single-colour 16-bit image of 10000 x 9500 pixels,
made with libjxl.

The `quarters` images are 64 x 48 pixels: red, green, blue and white, from
the top left. They were made with Pillow and pillow-heif, the 10-bit one
with FFmpeg. `quarters-rotated.avif` and `quarters-transposed.avif` hold
the same pixels plus a rotation, and a rotation with mirroring.
`assets/probe.heic`, which is part of the DLL, was made the same way.
