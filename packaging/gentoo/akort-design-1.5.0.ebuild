# Copyright 2026 Gentoo Authors
# Distributed under the terms of the GNU General Public License v2

EAPI=8

CRATES="
	adler2@2.0.1
	aho-corasick@1.1.5
	allocator-api2@0.2.22
	android_system_properties@0.1.7
	arrayref@0.3.9
	arrayvec@0.7.9
	ash@0.38.0+1.3.281
	autocfg@1.5.2
	base64@0.22.1
	base64@0.23.1
	bit-set@0.11.1
	bit-vec@0.10.2
	bitflags@2.13.2
	block-buffer@0.12.3
	block2@0.6.2
	bumpalo@3.20.4
	bytemuck@1.25.2
	bytemuck_derive@1.12.1
	byteorder-lite@0.1.0
	cfg-if@1.0.5
	cfg_aliases@0.2.2
	codespan-reporting@0.13.1
	concurrent-queue@2.5.0
	const-oid@0.10.3
	core_maths@0.1.1
	cosmic-text@0.19.0
	cpufeatures@0.3.2
	crc32fast@1.5.6
	crossbeam-utils@0.8.23
	crunchy@0.2.4
	crypto-common@0.2.2
	data-url@0.3.2
	digest@0.11.3
	dispatch2@0.3.1
	document-features@0.2.12
	equivalent@1.0.3
	errno@0.3.15
	euclid@0.22.14
	fastrand@2.5.0
	fdeflate@0.3.7
	flate2@1.1.11
	float-cmp@0.9.0
	foldhash@0.2.0
	font-types@0.11.3
	font-types@0.12.7
	fontconfig-parser@0.5.9
	fontdb@0.23.0
	fontdb@0.24.0
	futures-core@0.3.34
	futures-executor@0.3.34
	futures-task@0.3.34
	futures-util@0.3.34
	getrandom@0.4.4
	gpu-allocator@0.28.0
	half@2.7.1
	harfrust@0.15.0
	harfrust@0.5.2
	hashbrown@0.16.1
	hashbrown@0.17.2
	hex@0.4.3
	hybrid-array@0.4.16
	image-webp@0.2.5
	image@0.25.10
	imagesize@0.15.0
	indexmap@2.15.0
	itoa@1.0.19
	js-sys@0.3.107
	kurbo@0.13.2
	libc@0.2.192
	libloading@0.8.9
	libm@0.2.16
	linebender_resource_handle@0.1.1
	linux-raw-sys@0.12.1
	litrs@1.1.0
	lock_api@0.4.14
	log@0.4.35
	macro_rules_attribute-proc_macro@0.2.3
	macro_rules_attribute@0.2.3
	memchr@2.8.4
	memmap2@0.9.12
	miniz_oxide@0.8.9
	miniz_oxide@0.9.1
	moxcms@0.8.2
	naga-types@31.0.1
	naga@31.0.1
	num-traits@0.2.19
	objc2-core-foundation@0.3.2
	objc2-core-graphics@0.3.2
	objc2-encode@4.1.0
	objc2-foundation@0.3.2
	objc2-io-surface@0.3.2
	objc2-metal@0.3.2
	objc2-quartz-core@0.3.2
	objc2@0.6.5
	once_cell@1.21.4
	ordered-float@5.5.1
	parking_lot@0.12.5
	parking_lot_core@0.9.12
	pastey@0.2.3
	pico-args@0.5.0
	pin-project-lite@0.2.19
	png@0.18.1
	polycool@0.4.0
	portable-atomic-util@0.2.8
	portable-atomic@1.15.0
	presser@0.3.1
	proc-macro2@1.0.107
	profiling@1.0.18
	pxfm@0.2.2
	quick-error@2.0.1
	quick-xml@0.41.0
	quote@1.0.47
	r-efi@7.2.0
	range-alloc@0.1.5
	rangemap@1.10.0
	raw-window-handle@0.6.2
	raw-window-metal@1.1.0
	read-fonts@0.37.0
	read-fonts@0.46.0
	read-fonts@0.47.0
	redox_syscall@0.5.18
	regex-automata@0.4.19
	regex-syntax@0.8.12
	regex@1.13.2
	renderdoc-sys@1.1.0
	resvg@0.50.0
	rgb@0.8.53
	roxmltree@0.21.3
	rustc-hash@1.1.0
	rustc-hash@2.1.5
	rustix@1.1.6
	rustversion@1.0.23
	ruzstd@0.8.3
	scopeguard@1.2.0
	self_cell@1.3.0
	serde@1.0.230
	serde_core@1.0.230
	serde_derive@1.0.230
	serde_json@1.0.157
	serde_spanned@0.6.9
	sha2@0.11.3
	simd-adler32@0.3.10
	simplecss@0.2.2
	siphasher@1.0.5
	skrifa@0.40.0
	skrifa@0.49.0
	skrifa@0.50.0
	slab@0.4.12
	slotmap@1.1.1
	smallvec@1.16.7
	smol_str@0.3.7
	spirv@0.4.0+sdk-1.4.341.0
	stable_deref_trait@1.2.1
	static_assertions@1.1.0
	strict-num@0.1.1
	svgtypes@0.16.2
	swash@0.2.11
	syn@2.0.119
	syn@3.0.10
	synstructure@0.14.0
	sys-locale@0.3.2
	taffy@0.16.1
	tempfile@3.27.0
	termcolor@1.4.1
	thiserror-impl@2.0.21
	thiserror@2.0.21
	tiny-skia-path@0.12.0
	tiny-skia@0.12.0
	tinyvec@1.13.3
	tokio@1.55.0
	toml@0.8.23
	toml_datetime@0.6.11
	toml_edit@0.22.27
	toml_write@0.1.2
	ttf-parser@0.25.1
	twox-hash@2.1.5
	typenum@1.20.1
	unicode-bidi@0.3.18
	unicode-ident@1.0.27
	unicode-linebreak@0.1.5
	unicode-script@0.5.9
	unicode-segmentation@1.14.0
	unicode-vo@0.1.0
	unicode-width@0.2.3
	usvg@0.50.0
	version_check@0.9.5
	wasm-bindgen-futures@0.4.80
	wasm-bindgen-macro-support@0.2.130
	wasm-bindgen-macro@0.2.130
	wasm-bindgen-shared@0.2.130
	wasm-bindgen@0.2.130
	web-sys@0.3.107
	wgpu-core-deps-apple@31.0.1
	wgpu-core-deps-linux-android-bsd@31.0.1
	wgpu-core-deps-windows@31.0.1
	wgpu-core@31.0.1
	wgpu-hal@31.0.1
	wgpu-naga-bridge@31.0.1
	wgpu-sync@31.0.1
	wgpu-types@31.0.1
	wgpu@31.0.1
	winapi-util@0.1.11
	windows-collections@0.3.2
	windows-core@0.62.2
	windows-future@0.3.2
	windows-implement@0.60.2
	windows-interface@0.59.3
	windows-link@0.2.1
	windows-numerics@0.3.1
	windows-result@0.4.1
	windows-strings@0.5.1
	windows-sys@0.61.2
	windows-threading@0.2.1
	windows@0.62.2
	winnow@0.7.15
	xmlwriter@0.1.0
	yazi@0.2.2
	yoke-derive@0.8.4
	yoke@0.8.4
	zeno@0.3.3
	zerocopy-derive@0.8.66
	zerocopy@0.8.66
	zerofrom-derive@0.1.8
	zerofrom@0.1.8
	zlib-rs@0.6.10
	zmij@1.0.23
	zune-core@0.5.5
	zune-jpeg@0.5.17
"

RUST_MIN_VER="1.100.1"

inherit cargo optfeature

DESCRIPTION="Headless UI design engine, compiler, linter, VCS toolkit, and Figma MCP server"
HOMEPAGE="https://github.com/akort-org/akort-design"
SRC_URI="
	https://github.com/akort-org/akort-design/archive/refs/tags/v${PV}.tar.gz -> ${P}.tar.gz
	${CARGO_CRATE_URIS}
"

LICENSE="MIT OFL-1.1 ISC"
# Dependent crate licenses
LICENSE+="
	Apache-2.0 BSD BSD-2 ISC MIT Unicode-3.0 ZLIB
"
SLOT="0"
KEYWORDS="~amd64 ~arm64"

QA_FLAGS_IGNORED="usr/bin/${PN}"

DOCS=( README.md THIRD_PARTY_NOTICES.md )

src_compile() {
	cargo_src_compile --bin akort-design
}

src_test() {
	OPENPENCIL_FONT_DIRS="${S}/assets/fonts" cargo_src_test --lib
}

src_install() {
	dobin "$(cargo_target_dir)/${PN}"
	einstalldocs
	docinto licenses
	dodoc assets/fonts/OFL-Inter.txt assets/fonts/OFL-JetBrainsMono.txt assets/icons/Lucide-LICENSE.txt
}

pkg_postinst() {
	optfeature "GPU-accelerated rendering via Vulkan" media-libs/vulkan-loader
}
