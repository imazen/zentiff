# Upstream source and maintenance

| Code | Source | License |
| --- | --- | --- |
| TIFF in `src/` | [image-rs/image-tiff](https://github.com/image-rs/image-tiff) main at `3302936b08e2260d4c66f40f51170efbb1fded4c`, with the fork changes from `6856a860346265947d9049f4d2019aad5beb562f` | [MIT](LICENSE) |
| CCITT in `fax/src/` | [pdf-rs/fax](https://github.com/pdf-rs/fax) master at `b05f0d3b347592233099dcd73519a2d3fe551841` | [MIT](fax/LICENSE) |
| zentiff in `zentiff/src/` | [imazen/zenextras](https://github.com/imazen/zenextras) at `16040be23398110a100792fe2b73b55829425ae6` | [AGPL-3.0-only](zentiff/LICENSE) OR LicenseRef-Imazen-Commercial |

Keep `fork-history-6856a860` available for consumers pinned to the old TIFF
package. The root manifest now defines the only publishable package,
`zentiff`. Its library entry point is `zentiff/src/lib.rs`, which includes the
TIFF and CCITT source trees as private modules. Cargo can package both trees
because they are inside the package root. The upstream directories remain
in place. [The image-tiff README](README.image-tiff.md) and both MIT notices
remain in the repository.

The Rust integration changes qualify module paths and use safe byte casts
through bytemuck. The CCITT encoder stays available to its decoder unit
tests. Production TIFF encoding uses the existing TIFF encoder. The
source package includes both codec implementations and their licenses.
Test fixtures and the upstream standalone build remain available in Git.

## Synchronizing image-tiff

Run `just sync-upstream` from the repository root. It fetches upstream
main and uses `git merge-tree` to report a hypothetical merge without
changing the working tree or branch. Review any conflicts, especially in
`Cargo.toml`, `README.md` and workflow files. The old standalone test and
benchmark paths remain available in the fork history. On a topic branch,
merge the reviewed upstream tip, keep the root zentiff manifest, and adapt
any new TIFF modules to the private namespace. Re-run the wrapper suite,
the package verification and exact corpus parity. For CCITT updates, compare
`fax/src/` directly with the source revision, preserve the checked-in
decode tables and re-run the TIFF fax and collection fixtures.

The linear fork series ends at the 12-bit JPEG reference-build commit.
Its tree matches the pinned fork before zentiff integration. Candidate
upstream submissions include directory and scratch limits, tiled planar
and float prediction, CCITT edge cases, and the independent 24-bit
endian, SGILog and predictor fixes. The legacy compression additions
can be reviewed by codec. The zentiff wrapper and local CI are maintained here.
