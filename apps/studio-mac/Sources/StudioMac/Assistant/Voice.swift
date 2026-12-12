import AVFoundation
import Foundation
import Speech

/// Dictation into the spotlight: `SFSpeechRecognizer` on the microphone through `AVAudioEngine`. The button only shows
/// when the binary carries the usage descriptions (an embedded Info.plist, see Package.swift) and speech is not
/// denied; an unbundled binary may still not get the system's permission prompt.
@MainActor
final class Voice: ObservableObject {
    @Published var transcript = ""
    private var engine: AVAudioEngine?
    private var task: SFSpeechRecognitionTask?
    private var request: SFSpeechAudioBufferRecognitionRequest?

    var available: Bool {
        guard Bundle.main.object(forInfoDictionaryKey: "NSSpeechRecognitionUsageDescription") != nil,
              Bundle.main.object(forInfoDictionaryKey: "NSMicrophoneUsageDescription") != nil else { return false }
        let s = SFSpeechRecognizer.authorizationStatus()
        return s != .denied && s != .restricted && SFSpeechRecognizer()?.isAvailable == true
    }

    func start(_ done: @escaping (Bool, String?) -> Void) {
        SFSpeechRecognizer.requestAuthorization { status in
            Task { @MainActor in
                guard status == .authorized, let rec = SFSpeechRecognizer(), rec.isAvailable else { done(false, "Speech recognition is not allowed for Pyro Studio (System Settings, Privacy)."); return }
                AVCaptureDevice.requestAccess(for: .audio) { granted in
                    Task { @MainActor in
                        guard granted else { done(false, "Microphone access is not allowed for Pyro Studio (System Settings, Privacy)."); return }
                        self.begin(rec, done)
                    }
                }
            }
        }
    }

    private func begin(_ rec: SFSpeechRecognizer, _ done: (Bool, String?) -> Void) {
        let engine = AVAudioEngine()
        let req = SFSpeechAudioBufferRecognitionRequest()
        req.shouldReportPartialResults = true
        let input = engine.inputNode
        input.installTap(onBus: 0, bufferSize: 1024, format: input.outputFormat(forBus: 0)) { buf, _ in req.append(buf) }
        do { engine.prepare(); try engine.start() } catch { done(false, "The microphone could not start: \(error.localizedDescription)"); return }
        self.engine = engine
        request = req
        task = rec.recognitionTask(with: req) { [weak self] result, error in
            Task { @MainActor in
                if let r = result { self?.transcript = r.bestTranscription.formattedString }
                if error != nil || result?.isFinal == true { self?.stop() }
            }
        }
        done(true, nil)
    }

    func stop() {
        engine?.stop()
        engine?.inputNode.removeTap(onBus: 0)
        request?.endAudio()
        task?.cancel()
        engine = nil; request = nil; task = nil
    }
}
