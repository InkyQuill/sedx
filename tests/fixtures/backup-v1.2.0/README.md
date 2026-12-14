# sedx 1.2.0 backup

The `v1.2.0` binary built from commit
`f7b66b3c464edc754a74927080d5079e03eca431` produced these files after running
`sedx 's/foo/bar/' input.txt` on a file containing `legacy foo\n`.
The tests replace the two absolute paths in `operation.json` when installing
the fixture in a temporary directory.
