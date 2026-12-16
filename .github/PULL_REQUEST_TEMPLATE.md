## Description
<!-- Provide a clear summary of the changes introduced by this pull request. -->

## Type of Change
- [ ] Bug fix (non-breaking change which fixes an issue)
- [ ] New feature (non-breaking change which adds functionality)
- [ ] Refactoring / Code quality improvement
- [ ] Documentation update

## Verification & Quality Checklist
Before submitting, please ensure your changes pass all local verification gates:

- [ ] Code is formatted cleanly (`cargo fmt --all -- --check`)
- [ ] No compiler warnings or clippy lints (`cargo clippy --all-targets -- -D warnings`)
- [ ] All unit and integration tests pass (`cargo test`)
- [ ] UI script verification succeeds (`node tools/check-ui.mjs`)
- [ ] Specification gate passes (`rust-anything spec check .`)
- [ ] Zero telemetry or tracking code added
- [ ] Tested on Windows 11 / 10

## Screenshots / Video (if applicable)
<!-- Add visual proof if modifying UI, New Tab, or chrome controls. -->
