// Local audition only. No account, upload, enrollment or change to the selected voice.
import Foundation
import AVFoundation
import CryptoKit
import SwiftUI
import UniformTypeIdentifiers

enum PreviewError: Error { case unsupported, invalid, failed }

struct ReferencePlan {
    let name: String
    let transcript: String
    let sample: URL
    func request(seconds: Double, consent: Bool, output: URL, root: URL) throws -> Data {
        guard consent, (5...30).contains(seconds), sample.isFileURL, sample.pathExtension.lowercased()=="wav",
              ["pocket-tts","ming-tts-native"].contains(name) else { throw PreviewError.invalid }
        var ref = ["path":sample.path]
        if name == "ming-tts-native" {
            let text = transcript.trimmingCharacters(in:.whitespacesAndNewlines)
            guard !text.isEmpty, text.utf8.count <= 4096 else { throw PreviewError.invalid }
            ref["text"] = text
        }
        // No stock voice field. A preset can otherwise override conditioning.
        let req: [String:Any] = ["v":1, "model":name, "weights_dir":root.appendingPathComponent("weights").path,
            "op":"speak", "text":"Here is a short preview of how this voice sounds.",
            "reference":ref, "stream":false, "native_output":output.path]
        return try JSONSerialization.data(withJSONObject:req)
    }
}

func wav(_ url: URL, output: Bool) throws -> (Data,Double) {
    let info = try url.resourceValues(forKeys:[.isRegularFileKey,.isSymbolicLinkKey,.fileSizeKey])
    guard info.isRegularFile == true, info.isSymbolicLink != true, let size=info.fileSize,
          (44...64*1024*1024).contains(size) else { throw PreviewError.invalid }
    let bytes = try Data(contentsOf:url)
    guard bytes.count==size, bytes.prefix(4)==Data("RIFF".utf8), bytes[8..<12]==Data("WAVE".utf8) else { throw PreviewError.invalid }
    let file=try AVAudioFile(forReading:url)
    let f=file.fileFormat
    let seconds=Double(file.length)/f.sampleRate
    guard f.streamDescription.pointee.mFormatID == kAudioFormatLinearPCM,
          (1...8).contains(f.channelCount), (8000...192000).contains(f.sampleRate),
          seconds>0, seconds<=30, !output || f.commonFormat == .pcmFormatFloat32 else { throw PreviewError.invalid }
    return (bytes,seconds)
}

#if !PREVIEW_TEST
@MainActor final class Session: ObservableObject {
    @Published var url: URL?
    @Published var transcript = ""
    @Published var consent = false
    @Published var status = ""
    @Published var busy = false
    var child: Process?
    var player: AVAudioPlayer?
    var generation = UUID()
    let name: String
    let root: URL
    let hash: String
    init?() {
        let args=CommandLine.arguments
        guard args.count==3, ["pkg:heimdall.pocket-tts","pkg:heimdall.ming-tts-native"].contains(args[1]),
              args[2].hasPrefix("/") else { return nil }
        name=String(args[1].dropFirst("pkg:heimdall.".count))
        root=URL(fileURLWithPath:args[2],isDirectory:true)
        let lock=Bundle.main.bundleURL.appendingPathComponent("Contents/Resources/optional-voices.json")
        guard let data=try? Data(contentsOf:lock),
              let specs=try? JSONSerialization.jsonObject(with:data) as? [String:[String:Any]],
              let pin=specs[name]?["approved_runtime_sha256"] as? String, pin.count==64 else { return nil }
        hash=pin
    }
    func reset(_ next:URL?) {
        generation=UUID()
        player?.stop()
        player=nil
        if let child, child.isRunning {
            child.terminate()
            DispatchQueue.global().asyncAfter(deadline:.now()+2) {
                if child.isRunning { kill(child.processIdentifier,SIGKILL) }
            }
        }
        child=nil
        busy=false
        url=next
        transcript=""
        consent=false
        status=""
    }
    func preview() {
        guard let source=url, consent, !busy else {return}
        player?.stop()
        let current=UUID()
        generation=current
        busy=true
        status="Preparing preview…"
        let plan=ReferencePlan(name:name,transcript:transcript,sample:source)
        let folder=FileManager.default.temporaryDirectory.appendingPathComponent(current.uuidString)
        let output=folder.appendingPathComponent("preview.wav")
        let fm=FileManager.default
        var created=false
        do {
            try fm.createDirectory(at:folder,withIntermediateDirectories:false,attributes:[.posixPermissions:0o700])
            created=true
            let held=source.startAccessingSecurityScopedResource()
            defer { if held {source.stopAccessingSecurityScopedResource()} }
            let (original,seconds)=try wav(source,output:false)
            let sample=folder.appendingPathComponent("source.wav")
            try original.write(to:sample,options:.withoutOverwriting)
            let request=try ReferencePlan(name:name,transcript:plan.transcript,sample:sample)
                .request(seconds:seconds,consent:consent,output:output,root:root)
            let executable=folder.appendingPathComponent("runtime")
            try fm.copyItem(at:root.appendingPathComponent("runtime"),to:executable)
            let attributes=try executable.resourceValues(forKeys:[.isRegularFileKey,.isSymbolicLinkKey,.fileSizeKey])
            guard attributes.isRegularFile==true, attributes.isSymbolicLink != true,
                  (attributes.fileSize ?? Int.max)<=512*1024*1024,
                  SHA256.hash(data:try Data(contentsOf:executable,options:.mappedIfSafe))
                    .map({String(format:"%02x",$0)}).joined()==hash else {throw PreviewError.unsupported}
            let input=folder.appendingPathComponent("request.json")
            try request.write(to:input,options:.withoutOverwriting)
            let process=Process()
            process.executableURL=executable
            process.arguments=["--heimdall-preview-v1"]
            process.currentDirectoryURL=folder
            process.environment=["HOME":folder.path,"TMPDIR":folder.path,"PATH":"/usr/bin:/bin"]
            process.standardInput=try FileHandle(forReadingFrom:input)
            process.standardOutput=FileHandle.nullDevice
            process.standardError=FileHandle.nullDevice
            process.terminationHandler={ p in
                let result = p.terminationStatus==0 ? try? wav(output,output:true).0 : nil
                try? FileManager.default.removeItem(at:folder)
                Task { @MainActor in
                    guard current==self.generation else {return}
                    self.child=nil
                    self.busy=false
                    guard let result,let player=try? AVAudioPlayer(data:result),player.play() else {
                        self.status="Preview unavailable";return
                    }
                    self.player=player
                    self.status="Playing preview"
                }
            }
            try process.run()
            child=process
            Task {
                try? await Task.sleep(nanoseconds:60_000_000_000)
                if self.generation==current && process.isRunning { self.reset(nil); self.status="Preview timed out" }
            }
        } catch {
            if created { try? fm.removeItem(at:folder) }
            status="Check the WAV, transcript and installed pack."
            busy=false
        }
    }
}

struct PreviewView: View {
    @ObservedObject var session: Session
    @State private var browse=false
    var body: some View {
        VStack(alignment:.leading,spacing:16) {
            Text(session.name=="pocket-tts" ? "Pocket TTS" : "Ming 3.0 TTS Tiny").font(.title2.bold())
            Button(session.url?.lastPathComponent ?? "Drop a WAV or choose a file") {browse=true}
                .lineLimit(1).frame(maxWidth:.infinity,minHeight:72)
                .background(.quaternary,in:RoundedRectangle(cornerRadius:12))
                .dropDestination(for:URL.self) {urls,_ in
                    guard urls.count==1,let url=urls.first,url.isFileURL,url.pathExtension.lowercased()=="wav" else {return false}
                    session.reset(url);return true
                }
                .fileImporter(isPresented:$browse,allowedContentTypes:[.wav]) {if case .success(let url)=$0 {session.reset(url)}}
            Text("5–30 seconds of one clear voice").foregroundStyle(.secondary)
            if session.name=="ming-tts-native" {
                TextField("Exact words in the recording",text:$session.transcript).disabled(session.busy)
            }
            Toggle("I have permission to use this voice",isOn:$session.consent).disabled(session.busy)
            HStack {
                Button("Preview") {session.preview()}.buttonStyle(.borderedProminent)
                    .disabled(session.busy || session.url==nil || !session.consent || (session.name=="ming-tts-native" && session.transcript.trimmingCharacters(in:.whitespacesAndNewlines).isEmpty))
                Button("Stop") {session.reset(nil)}
                Text(session.status).font(.caption)
            }
        }.padding(24).frame(width:460).onDisappear {session.reset(nil)}
    }
}

@main struct VoicePreview: App {
    @NSApplicationDelegateAdaptor(PreviewDelegate.self) var delegate
    var body: some Scene {
        Window("Voice preview",id:"preview") {
            if let session=delegate.session { PreviewView(session:session) }
            else { Text("Preview unavailable").padding() }
        }.windowResizability(.contentSize)
    }
}
@MainActor final class PreviewDelegate: NSObject,NSApplicationDelegate {
    let session=Session()
    func applicationShouldTerminateAfterLastWindowClosed(_ sender:NSApplication)->Bool { true }
    func applicationWillTerminate(_ notification: Notification) {
        guard let session, let child=session.child, child.isRunning else { return }
        session.reset(nil)
        child.waitUntilExit()
    }
}
#endif
