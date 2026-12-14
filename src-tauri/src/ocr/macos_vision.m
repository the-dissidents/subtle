#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Vision/Vision.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct SubtleVisionBox {
    char *text;
    float confidence;
    float x;
    float y;
    float width;
    float height;
} SubtleVisionBox;

typedef struct SubtleVisionResult {
    SubtleVisionBox *boxes;
    size_t count;
} SubtleVisionResult;

static CGImageRef subtle_create_cgimage_from_rgb(const uint8_t *rgb, uint32_t width, uint32_t height) {
    if (!rgb || width == 0 || height == 0) {
        return NULL;
    }
    size_t row_bytes = (size_t)width * 3;
    size_t total_bytes = row_bytes * (size_t)height;
    CFDataRef data = CFDataCreate(kCFAllocatorDefault, rgb, (CFIndex)total_bytes);
    if (!data) {
        return NULL;
    }
    CGDataProviderRef provider = CGDataProviderCreateWithCFData(data);
    CFRelease(data);
    if (!provider) {
        return NULL;
    }
    CGColorSpaceRef space = CGColorSpaceCreateDeviceRGB();
    CGImageRef image = CGImageCreate(
        width,
        height,
        8,
        24,
        row_bytes,
        space,
        (CGBitmapInfo)kCGImageAlphaNone,
        provider,
        NULL,
        false,
        kCGRenderingIntentDefault
    );
    CGColorSpaceRelease(space);
    CGDataProviderRelease(provider);
    return image;
}

SubtleVisionResult subtle_macos_vision_ocr(
    const uint8_t *rgb,
    uint32_t width,
    uint32_t height,
    const char *lang_hint,
    int fast_detect_only
) {
    SubtleVisionResult out = { NULL, 0 };
    @autoreleasepool {
        CGImageRef cg_img = subtle_create_cgimage_from_rgb(rgb, width, height);
        if (!cg_img) {
            return out;
        }

        VNRecognizeTextRequest *req = [[VNRecognizeTextRequest alloc] init];
        req.recognitionLevel = fast_detect_only
            ? VNRequestTextRecognitionLevelFast
            : VNRequestTextRecognitionLevelAccurate;
        req.usesLanguageCorrection = NO;

        if (!fast_detect_only) {
            NSString *hint = lang_hint ? [NSString stringWithUTF8String:lang_hint] : @"auto";
            if ([hint isEqualToString:@"zh-Hans"]) {
                req.recognitionLanguages = @[@"zh-Hans", @"en-US"];
            } else if ([hint isEqualToString:@"zh-Hant"]) {
                req.recognitionLanguages = @[@"zh-Hant", @"en-US"];
            } else if ([hint isEqualToString:@"ja"]) {
                req.recognitionLanguages = @[@"ja-JP", @"en-US"];
            } else if ([hint isEqualToString:@"en"]) {
                req.recognitionLanguages = @[@"en-US"];
            } else if ([hint isEqualToString:@"fr"]) {
                req.recognitionLanguages = @[@"fr-FR", @"en-US"];
            } else if ([hint isEqualToString:@"de"]) {
                req.recognitionLanguages = @[@"de-DE", @"en-US"];
            } else if ([hint isEqualToString:@"it"]) {
                req.recognitionLanguages = @[@"it-IT", @"en-US"];
            } else if ([hint isEqualToString:@"es"]) {
                req.recognitionLanguages = @[@"es-ES", @"en-US"];
            } else {
                req.recognitionLanguages = @[@"zh-Hans", @"zh-Hant", @"ja-JP", @"ko-KR", @"en-US", @"fr-FR", @"de-DE", @"es-ES", @"it-IT"];
            }
        }

        VNImageRequestHandler *handler = [[VNImageRequestHandler alloc] initWithCGImage:cg_img options:@{}];
        NSError *err = nil;
        BOOL ok = [handler performRequests:@[req] error:&err];
        CGImageRelease(cg_img);
        if (!ok || err != nil) {
            return out;
        }

        NSArray<VNRecognizedTextObservation *> *results = req.results;
        if (!results || results.count == 0) {
            return out;
        }

        SubtleVisionBox *arr = (SubtleVisionBox *)calloc(results.count, sizeof(SubtleVisionBox));
        if (!arr) {
            return out;
        }

        size_t written = 0;
        for (VNRecognizedTextObservation *obs in results) {
            VNRecognizedText *top = [[obs topCandidates:1] firstObject];
            const char *utf8 = top ? [top.string UTF8String] : "";
            if (!fast_detect_only && (!utf8 || utf8[0] == '\0')) {
                continue;
            }
            CGRect bb = obs.boundingBox; // Normalized bottom-left origin
            float px_x = (float)(bb.origin.x * (double)width);
            float px_w = (float)(bb.size.width * (double)width);
            float px_h = (float)(bb.size.height * (double)height);
            float px_y = (float)((1.0 - bb.origin.y - bb.size.height) * (double)height);

            arr[written].text = strdup(utf8 ? utf8 : "box");
            arr[written].confidence = top ? (float)top.confidence : (float)obs.confidence;
            arr[written].x = px_x;
            arr[written].y = px_y;
            arr[written].width = px_w;
            arr[written].height = px_h;
            written++;
        }

        out.boxes = arr;
        out.count = written;
    }
    return out;
}

void subtle_macos_vision_free(SubtleVisionResult res) {
    if (res.boxes) {
        for (size_t i = 0; i < res.count; i++) {
            free(res.boxes[i].text);
        }
        free(res.boxes);
    }
}
