# Changelog

## [0.6.0](https://github.com/cmaurer/llm-code/compare/v0.5.0...v0.6.0) (2027-01-01)


### Features

* add /info to show the settings in use ([#19](https://github.com/cmaurer/llm-code/issues/19)) ([2df31f2](https://github.com/cmaurer/llm-code/commit/2df31f29fb4da8bd053897aeaf80d25614a6b901f6185f8582cbf0c539b1d608))
* add /resume, /diff, /init and options for scripts ([#22](https://github.com/cmaurer/llm-code/issues/22)) ([2af5683](https://github.com/cmaurer/llm-code/commit/2af5683780ed32e124bfb0e5596966acdac4bf2bf90093ee8a4c5447339829d4))
* use Claude Code's names for commands and options ([#21](https://github.com/cmaurer/llm-code/issues/21)) ([fba2ac7](https://github.com/cmaurer/llm-code/commit/fba2ac7d6157e3f1662e4ade767e1afa84a9fb967db94e50d3f4ac0608d16023))

## [0.5.0](https://github.com/cmaurer/llm-code/compare/v0.4.0...v0.5.0) (2026-12-29)


### Features

* add /compact to shorten a long conversation ([#16](https://github.com/cmaurer/llm-code/issues/16)) ([03669fe](https://github.com/cmaurer/llm-code/commit/03669fedcb80437c1c333228ce75309ea31ed6a39f7b0cc896e9fcf6f3d3bd72))
* add model settings, for all models or one at a time ([#18](https://github.com/cmaurer/llm-code/issues/18)) ([1eed293](https://github.com/cmaurer/llm-code/commit/1eed29363799bea78f16d69b110dd717caaa9aaca3517a293cb223839842862a))

## [0.4.0](https://github.com/cmaurer/llm-code/compare/v0.3.0...v0.4.0) (2026-12-29)


### Features

* add /undo, file mentions with Tab completion, and running your own commands with ! ([f1a68ed](https://github.com/cmaurer/llm-code/commit/f1a68edbb75e4fc81cc6361df3ebc261ed20e359c9bce60737ea4588b2d64d83))
* add custom commands ([#12](https://github.com/cmaurer/llm-code/issues/12)) ([eb869a6](https://github.com/cmaurer/llm-code/commit/eb869a6dfde7c2c5ccbcc110813a0de4f057b7cd5c736c6a2d73e7c099502a78))

## [0.3.0](https://github.com/cmaurer/llm-code/compare/v0.2.0...v0.3.0) (2026-12-29)


### Features

* use less of the model's context ([#10](https://github.com/cmaurer/llm-code/issues/10)) ([fb50401](https://github.com/cmaurer/llm-code/commit/fb504011d9a57cfc2dba3f10e97927bf9c00597b2801645b10b424132f3b8b9f))


### Bug Fixes

* keep the conversation when memory fills up, and warn only when it matters ([#7](https://github.com/cmaurer/llm-code/issues/7)) ([fb75312](https://github.com/cmaurer/llm-code/commit/fb7531214097a9fb09ef340740a803b6a2c1e2015cbb408a02db88ffeb404618))

## [0.2.0](https://github.com/cmaurer/llm-code/compare/v0.1.0...v0.2.0) (2026-12-29)


### Features

* publish to crates.io ([#5](https://github.com/cmaurer/llm-code/issues/5)) ([60cfbc4](https://github.com/cmaurer/llm-code/commit/60cfbc42da871f5074a29f0c6ce6a5480595d739cd2fe2d1902bb468df5e75de))

## 0.1.0 (2026-12-29)


### Features

* publish versioned releases with binaries for macOS and Linux ([eab9c1c](https://github.com/cmaurer/llm-code/commit/eab9c1c9731930b943ad06a7a97096e5857392811c2f76a57e022e8566b3b127))
* publish versioned releases with binaries for macOS and Linux ([499ee7e](https://github.com/cmaurer/llm-code/commit/499ee7e3e54f2fdb2a4fee42acd1545a10ee8195efa40476d28eb90fd4ac2f37))


### Bug Fixes

* handle requests larger than the model's memory ([b37bcb5](https://github.com/cmaurer/llm-code/commit/b37bcb528e944fbb11d0e4cdbc371c2d1b4c8a6469daf6a9013bc1fabbc8113f))
* never discard file contents before the model has read them ([34d8e2b](https://github.com/cmaurer/llm-code/commit/34d8e2b951f2db5dc32f3ac2dcaeb112acdd3d565812138e5051da676d5e70bb))
* say once when the model's memory is full, and trim less often ([9b91f2a](https://github.com/cmaurer/llm-code/commit/9b91f2a146aa725bc3876cfd42550a5228c2350cffc1fff3f9a0390610cfbbd9))
