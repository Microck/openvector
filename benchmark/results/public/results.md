# Vectorizer benchmark results: public set

101 images, measured 2026-11-30. ΔE00 and leak: lower is better. SSIM and edge F1: higher is better. Every SVG is drawn at its source's own pixel size and scored twice, flattened onto white and onto black; the ΔE00, SSIM and edge F1 columns are the mean of the two. The [README](../../README.md) explains the method and the conflict of interest: OpenVector's authors maintain this benchmark.

## Run

- Set: `public`, 101 images, digest `4cc4811c662c4b585c965aec10eecfa3cda1f71bbd468d304c30cd65a1a5df1b`
- Renderer: Chromium 159.0.8154.6 (Playwright 1.65.1), Node v24.21.0, linux 6.8.0-1047-oracle arm64
- Benchmark commit: 33a2f1b51c2cabbd2c40fd7bbb8042a80f910b03

| Engine | Version | Settings | Images |
|---|---|---|---:|
| AutoTrace | 0.40.0 | command-line defaults, on the image flattened onto white | 101 |
| AutoTrace, 16 colors | 0.40.0 | `-color-count 16`, on the image flattened onto white | 101 |
| ImageTracer.js | 1.2.6 | the 'default' preset | 101 |
| OpenVector | 0.1.7 (8bdd060) | `openvector vectorize` with no options (automatic mode) | 101 |
| Potrace | 1.16 | command-line defaults, on the image thresholded at 50% gray | 15 |
| VTracer | 1.0.0-alpha.4 | library defaults | 101 |

## All images

| Engine | n | Failed | ΔE00 mean | 95% CI | ΔE00 median | SSIM mean | SSIM median | Edge F1 mean | Edge F1 median | Leak mean | Anchors median | KB median |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| OpenVector | 101 | 0 | 1.7199 | [1.3719, 2.0916] | 0.9327 | 0.9025 | 0.9557 | 0.9385 | 0.9857 | 5.803% | 441.0 | 18.7 |
| ImageTracer.js | 101 | 0 | 2.7912 | [2.3469, 3.2763] | 1.9394 | 0.8759 | 0.9077 | 0.9542 | 0.9768 | 12.551% | 1,109.0 | 31.7 |
| VTracer | 101 | 0 | 2.9098 | [2.5097, 3.3653] | 2.3874 | 0.8705 | 0.9005 | 0.9381 | 0.9729 | 0.099% | 570.0 | 15.7 |
| AutoTrace, 16 colors | 101 | 0 | 9.3250 | [7.2863, 11.5662] | 4.1655 | 0.7234 | 0.7853 | 0.8912 | 0.9222 | 7.812% | 4,035.0 | 85.9 |
| AutoTrace | 101 | 0 | 17.2636 | [14.1121, 20.5578] | 11.4125 | 0.5592 | 0.6008 | 0.5546 | 0.6104 | 26.188% | 25,224.0 | 558.1 |

The interval is a 95% bootstrap interval of the mean over images (10,000 resamples). An engine that fails on an image is scored there as an empty SVG.

## Head to head against OpenVector

| Engine | ΔE00 gap | 95% CI | OpenVector wins | Ties | Losses | SSIM gap | 95% CI | Edge F1 gap | 95% CI |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| AutoTrace | +15.5437 | [12.5934, 18.6610] | 98 | 0 | 3 | -0.3433 | [-0.3895, -0.2976] | -0.3840 | [-0.4517, -0.3177] |
| AutoTrace, 16 colors | +7.6050 | [5.6206, 9.7873] | 98 | 0 | 3 | -0.1791 | [-0.2123, -0.1482] | -0.0473 | [-0.0682, -0.0286] |
| ImageTracer.js | +1.0712 | [0.8438, 1.3039] | 95 | 0 | 6 | -0.0266 | [-0.0413, -0.0118] | +0.0156 | [0.0057, 0.0263] |
| VTracer | +1.1899 | [0.8603, 1.5663] | 83 | 0 | 18 | -0.0320 | [-0.0488, -0.0145] | -0.0004 | [-0.0161, 0.0127] |

Each gap is the other engine minus OpenVector, averaged over the same images (paired). A positive ΔE00 gap, or a negative SSIM or edge F1 gap, favors OpenVector. When the 95% bootstrap interval includes zero, the set cannot tell the two apart on that metric. Wins, ties and losses compare ΔE00 per image at four decimals.

## Leaders by category

| Category | Lowest ΔE00 | Highest SSIM | Highest edge F1 | Lowest leak |
|---|---|---|---|---|
| All images | OpenVector (1.7199) | OpenVector (0.9025) | ImageTracer.js (0.9542) | VTracer (0.099%) |
| Flat logos and marks | OpenVector (0.1777) | OpenVector (0.9943) | OpenVector (0.9994) | VTracer (0.003%) |
| Line art and engravings | OpenVector (2.0955) | OpenVector (0.8921) | OpenVector (0.9811) | VTracer (0.000%) |
| Flat illustration | OpenVector (0.6463) | OpenVector (0.9830) | OpenVector (0.9928) | VTracer (0.000%) |
| Gradients and shaded icons | OpenVector (1.0739) | OpenVector (0.9450) | OpenVector (0.9525) | VTracer (0.000%) |
| Photos | OpenVector (4.2943) | VTracer (0.7981) | ImageTracer.js (0.8806) | VTracer (0.000%) |
| Low-quality JPEGs | OpenVector (1.9840) | OpenVector (0.8949) | VTracer (0.9462) | VTracer (0.000%) |
| Small icons (48 px or less) | OpenVector (2.6312) | OpenVector (0.9117) | ImageTracer.js (0.9920) | VTracer (0.810%) |
| Transparent-background art | OpenVector (0.8049) | OpenVector (0.9215) | ImageTracer.js (0.9308) | VTracer (0.021%) |

The engine with the best mean on each metric, among the color engines.

## By category

### Flat logos and marks

| Engine | n | ΔE00 mean | ΔE00 median | SSIM mean | SSIM median | Edge F1 mean | Edge F1 median | Leak mean | Anchors median |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| OpenVector | 14 | 0.1777 | 0.1752 | 0.9943 | 0.9940 | 0.9994 | 0.9997 | 1.761% | 113.5 |
| ImageTracer.js | 14 | 0.4491 | 0.4003 | 0.9747 | 0.9742 | 0.9992 | 0.9996 | 2.423% | 520.0 |
| VTracer | 14 | 0.8976 | 0.9108 | 0.9598 | 0.9663 | 0.9947 | 0.9979 | 0.003% | 130.5 |
| AutoTrace | 14 | 5.8484 | 0.8743 | 0.8866 | 0.9359 | 0.9526 | 0.9859 | 1.567% | 4,336.0 |
| AutoTrace, 16 colors | 14 | 5.9618 | 0.9546 | 0.8923 | 0.9479 | 0.9526 | 0.9860 | 1.362% | 2,943.5 |

### Line art and engravings

| Engine | n | ΔE00 mean | ΔE00 median | SSIM mean | SSIM median | Edge F1 mean | Edge F1 median | Leak mean | Anchors median |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| OpenVector | 15 | 2.0955 | 0.8516 | 0.8921 | 0.9596 | 0.9811 | 0.9994 | 2.793% | 4,447.0 |
| VTracer | 15 | 2.9640 | 1.8051 | 0.8234 | 0.8366 | 0.9647 | 0.9794 | 0.000% | 2,552.0 |
| ImageTracer.js | 15 | 3.5931 | 1.9394 | 0.7977 | 0.8947 | 0.9701 | 0.9971 | 18.796% | 10,944.0 |
| AutoTrace, 16 colors | 15 | 7.1050 | 1.7727 | 0.6644 | 0.8381 | 0.8924 | 0.9463 | 14.566% | 22,499.0 |
| AutoTrace | 15 | 15.0817 | 2.2537 | 0.5882 | 0.7956 | 0.5393 | 0.3594 | 33.112% | 53,585.0 |

### Flat illustration

| Engine | n | ΔE00 mean | ΔE00 median | SSIM mean | SSIM median | Edge F1 mean | Edge F1 median | Leak mean | Anchors median |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| OpenVector | 12 | 0.6463 | 0.4644 | 0.9830 | 0.9846 | 0.9928 | 0.9988 | 2.194% | 373.0 |
| VTracer | 12 | 1.1333 | 0.9456 | 0.9478 | 0.9496 | 0.9915 | 0.9951 | 0.000% | 449.0 |
| ImageTracer.js | 12 | 1.5623 | 1.6680 | 0.9412 | 0.9495 | 0.9782 | 0.9938 | 3.283% | 924.5 |
| AutoTrace | 12 | 1.6185 | 1.1238 | 0.8952 | 0.9252 | 0.9526 | 0.9763 | 2.897% | 6,576.5 |
| AutoTrace, 16 colors | 12 | 2.0243 | 1.7758 | 0.9320 | 0.9374 | 0.9666 | 0.9830 | 1.025% | 2,826.0 |

### Gradients and shaded icons

| Engine | n | ΔE00 mean | ΔE00 median | SSIM mean | SSIM median | Edge F1 mean | Edge F1 median | Leak mean | Anchors median |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| OpenVector | 13 | 1.0739 | 0.9896 | 0.9450 | 0.9496 | 0.9525 | 0.9586 | 1.761% | 486.0 |
| ImageTracer.js | 13 | 2.0430 | 1.4387 | 0.9115 | 0.9104 | 0.9388 | 0.9500 | 5.293% | 1,641.0 |
| AutoTrace, 16 colors | 13 | 2.6543 | 1.8954 | 0.8766 | 0.8904 | 0.9108 | 0.9236 | 0.817% | 3,694.0 |
| VTracer | 13 | 3.3795 | 1.9871 | 0.8941 | 0.9130 | 0.9360 | 0.9519 | 0.000% | 629.0 |
| AutoTrace | 13 | 8.9916 | 5.6198 | 0.6206 | 0.6564 | 0.5216 | 0.5841 | 8.413% | 31,992.0 |

### Photos

| Engine | n | ΔE00 mean | ΔE00 median | SSIM mean | SSIM median | Edge F1 mean | Edge F1 median | Leak mean | Anchors median |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| OpenVector | 13 | 4.2943 | 4.3184 | 0.6808 | 0.6850 | 0.7968 | 0.8377 | 13.459% | 5,433.0 |
| VTracer | 13 | 4.3527 | 3.8969 | 0.7981 | 0.8090 | 0.8707 | 0.9142 | 0.000% | 36,241.0 |
| ImageTracer.js | 13 | 5.7333 | 5.7135 | 0.7656 | 0.7801 | 0.8806 | 0.8925 | 15.202% | 39,325.0 |
| AutoTrace, 16 colors | 13 | 9.4871 | 9.6563 | 0.5319 | 0.5331 | 0.8112 | 0.8416 | 19.224% | 43,644.0 |
| AutoTrace | 13 | 36.4270 | 37.3567 | 0.0917 | 0.0606 | 0.0751 | 0.0621 | 90.325% | 420,200.0 |

### Low-quality JPEGs

| Engine | n | ΔE00 mean | ΔE00 median | SSIM mean | SSIM median | Edge F1 mean | Edge F1 median | Leak mean | Anchors median |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| OpenVector | 11 | 1.9840 | 1.4526 | 0.8949 | 0.9490 | 0.9293 | 0.9822 | 5.618% | 773.0 |
| VTracer | 11 | 3.2432 | 2.7159 | 0.8677 | 0.8903 | 0.9462 | 0.9780 | 0.000% | 3,866.0 |
| ImageTracer.js | 11 | 3.4517 | 2.3713 | 0.8764 | 0.9077 | 0.9365 | 0.9547 | 8.472% | 5,119.0 |
| AutoTrace, 16 colors | 11 | 5.3454 | 4.4579 | 0.7391 | 0.7981 | 0.8368 | 0.8252 | 5.990% | 6,167.0 |
| AutoTrace | 11 | 14.8276 | 11.5066 | 0.5381 | 0.5967 | 0.3803 | 0.3930 | 30.908% | 55,281.0 |

### Small icons (48 px or less)

| Engine | n | ΔE00 mean | ΔE00 median | SSIM mean | SSIM median | Edge F1 mean | Edge F1 median | Leak mean | Anchors median |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| OpenVector | 12 | 2.6312 | 2.3339 | 0.9117 | 0.9304 | 0.9608 | 0.9805 | 12.114% | 56.0 |
| ImageTracer.js | 12 | 3.3610 | 3.2289 | 0.8498 | 0.8569 | 0.9920 | 0.9952 | 21.408% | 152.5 |
| VTracer | 12 | 4.3654 | 3.5363 | 0.8014 | 0.8391 | 0.9510 | 0.9706 | 0.810% | 59.0 |
| AutoTrace, 16 colors | 12 | 16.1543 | 11.6102 | 0.5261 | 0.4556 | 0.8906 | 0.9241 | 17.166% | 353.5 |
| AutoTrace | 12 | 20.4192 | 15.6661 | 0.4104 | 0.3357 | 0.6230 | 0.7519 | 23.418% | 739.0 |

### Transparent-background art

| Engine | n | ΔE00 mean | ΔE00 median | SSIM mean | SSIM median | Edge F1 mean | Edge F1 median | Leak mean | Anchors median |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| OpenVector | 11 | 0.8049 | 0.9779 | 0.9215 | 0.9033 | 0.8799 | 0.8619 | 8.021% | 546.0 |
| ImageTracer.js | 11 | 2.1438 | 1.5889 | 0.9017 | 0.9084 | 0.9308 | 0.9652 | 26.894% | 972.0 |
| VTracer | 11 | 3.1534 | 3.2034 | 0.8730 | 0.8869 | 0.8318 | 0.9243 | 0.021% | 870.0 |
| AutoTrace, 16 colors | 11 | 28.8184 | 32.7318 | 0.6061 | 0.5553 | 0.8558 | 0.8158 | 0.608% | 2,342.0 |
| AutoTrace | 11 | 37.9566 | 38.7079 | 0.4001 | 0.3878 | 0.3400 | 0.0738 | 17.001% | 57,677.0 |

## Black and white subset

| Engine | n | ΔE00 on white | ΔE00 on black | SSIM on white | Edge F1 on white | Anchors median | KB median |
|---|---:|---:|---:|---:|---:|---:|---:|
| OpenVector | 15 | 2.0322 | 2.1587 | 0.8968 | 0.9833 | 4,447.0 | 195.5 |
| VTracer | 15 | 2.9640 | 2.9640 | 0.8234 | 0.9647 | 2,552.0 | 60.3 |
| ImageTracer.js | 15 | 3.2905 | 3.8957 | 0.8129 | 0.9730 | 10,944.0 | 238.0 |
| AutoTrace, 16 colors | 15 | 6.8886 | 7.3215 | 0.6560 | 0.8916 | 22,499.0 | 510.3 |
| Potrace | 15 | 7.4652 | 69.0955 | 0.7732 | 0.9427 | 1,522.0 | 27.5 |
| AutoTrace | 15 | 11.5075 | 18.6559 | 0.6083 | 0.5330 | 53,585.0 | 1,237.5 |

The line art images, with the black-and-white engines next to the color ones. A black-and-white tracer draws ink and leaves the paper clear by design, so it is ranked on white; the black column shows what that costs on a dark page.

## White against black on transparent sources

| Engine | n | ΔE00 on white | ΔE00 on black | Leak mean |
|---|---:|---:|---:|---:|
| OpenVector | 11 | 0.7552 | 0.8545 | 8.021% |
| ImageTracer.js | 11 | 2.0158 | 2.2718 | 26.894% |
| VTracer | 11 | 2.6985 | 3.6083 | 0.021% |
| AutoTrace, 16 colors | 11 | 1.8593 | 55.7774 | 0.608% |
| AutoTrace | 11 | 10.2087 | 65.7046 | 17.001% |

An engine that paints an opaque background behind transparent art looks fine on a page of that color and wrong on any other. The gap between the two columns is that cost.

## Quality against anchor points

| Engine | Anchors median | KB median | ΔE00 mean | Edge F1 mean | On the frontier |
|---|---:|---:|---:|---:|---:|
| OpenVector | 441.0 | 18.7 | 1.7199 | 0.9385 | yes |
| VTracer | 570.0 | 15.7 | 2.9098 | 0.9381 | no |
| ImageTracer.js | 1,109.0 | 31.7 | 2.7912 | 0.9542 | no |
| AutoTrace, 16 colors | 4,035.0 | 85.9 | 9.3250 | 0.8912 | no |
| AutoTrace | 25,224.0 | 558.1 | 17.2636 | 0.5546 | no |

An engine is on the frontier when no other engine has both fewer anchor points and lower mean ΔE00. Fewer anchors make an SVG smaller and easier to edit, so low error bought with many times the anchors is a different trade, not a plain win. [viewer.html](viewer.html) plots this per category.

## Where OpenVector loses

OpenVector has the lowest ΔE00 on 80 of 101 images. The largest gaps to the best other engine:

| Image | Category | OpenVector ΔE00 | Best other | Its ΔE00 | Gap |
|---|---|---:|---:|---:|---:|
| small-twemoji-bee-32 | small | 7.0594 | ImageTracer.js | 3.6605 | +3.3989 |
| photo-paella | photo | 5.6399 | VTracer | 4.0630 | +1.5769 |
| photo-bananas | photo | 4.7661 | VTracer | 3.5466 | +1.2195 |
| photo-cosmos | photo | 4.8944 | VTracer | 3.7063 | +1.1881 |
| illus-cow | illustration | 2.5749 | ImageTracer.js | 1.6462 | +0.9287 |
| grad-tango-important | gradient | 2.6486 | AutoTrace, 16 colors | 1.7506 | +0.8979 |
| small-fluent-hamster-48 | small | 4.7947 | ImageTracer.js | 3.9980 | +0.7967 |
| photo-colonial-house | photo | 5.6786 | VTracer | 4.9589 | +0.7197 |
| small-fluent-fire-48 | small | 2.9003 | ImageTracer.js | 2.2266 | +0.6737 |
| photo-go-away-bird | photo | 5.2647 | VTracer | 4.5920 | +0.6727 |
| lowq-photo-bananas-q20 | lowq | 5.2031 | VTracer | 4.6362 | +0.5669 |
| grad-python | gradient | 1.1613 | ImageTracer.js | 0.6474 | +0.5139 |
