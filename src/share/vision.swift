// Face / person / possible-number-plate helper for `dji-offload share`.
// Usage: swift vision.swift IMAGE... ; prints one JSON object per image.
// A helper to point a human at pictures worth a look, not a guarantee.
import Foundation
import Vision
import CoreGraphics
import ImageIO

func detect(_ path: String) -> [String: Any] {
    var out: [String: Any] = ["file": path, "faces": 0, "people": 0, "plates": 0]
    guard let src = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil),
          let img = CGImageSourceCreateImageAtIndex(src, 0, nil) else {
        out["error"] = "unreadable"
        return out
    }
    let face = VNDetectFaceRectanglesRequest()
    let human = VNDetectHumanRectanglesRequest()
    human.upperBodyOnly = false
    let handler = VNImageRequestHandler(cgImage: img, options: [:])
    do {
        try handler.perform([face, human])
    } catch {
        out["error"] = "\(error)"
        return out
    }
    out["faces"] = face.results?.count ?? 0
    out["people"] = human.results?.count ?? 0

    // Number plates: Vision has no plate detector, so look for short
    // letter+digit strings in recognised text. Optional: some machines
    // (virtual machines) cannot run text recognition.
    let text = VNRecognizeTextRequest()
    text.recognitionLevel = .fast
    text.usesLanguageCorrection = false
    let textHandler = VNImageRequestHandler(cgImage: img, options: [:])
    var plates = 0
    if (try? textHandler.perform([text])) != nil {
        for obs in text.results ?? [] {
            guard let cand = obs.topCandidates(1).first else { continue }
            let s = cand.string.filter { $0.isLetter || $0.isNumber }
            if s.count >= 5 && s.count <= 8
                && s.contains(where: { $0.isLetter }) && s.contains(where: { $0.isNumber }) {
                plates += 1
            }
        }
    }
    out["plates"] = plates
    return out
}

for p in CommandLine.arguments.dropFirst() {
    let d = detect(p)
    if let data = try? JSONSerialization.data(withJSONObject: d),
       let s = String(data: data, encoding: .utf8) {
        print(s)
    }
}
