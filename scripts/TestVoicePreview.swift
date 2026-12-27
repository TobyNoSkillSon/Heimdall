import Foundation
import AVFoundation

@main struct Check {
    static func main() throws {
        let root=FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at:root,withIntermediateDirectories:false)
        defer {try? FileManager.default.removeItem(at:root)}
        let src=root.appendingPathComponent("reference.wav")
        let out=root.appendingPathComponent("out.wav")
        let format=AVAudioFormat(standardFormatWithSampleRate:44100,channels:2)!
        do {
            let frame=AVAudioPCMBuffer(pcmFormat:format,frameCapacity:220500)!
            frame.frameLength=220500
            for c in 0..<2 {
                let f=frame.floatChannelData![c]
                for i in 0..<220500 { f[i] = [Float(-0.0),1.25,Float.leastNonzeroMagnitude,-0.75][(i+c)%4] }
            }
            let file=try AVAudioFile(forWriting:src,settings:format.settings)
            try file.write(from:frame)
        }
        let original=try Data(contentsOf:src)
        let (bytes,seconds)=try wav(src,output:true)
        precondition(bytes==original && seconds==5)
        func make(_ name:String,_ text:String="",_ duration:Double=5,_ consent:Bool=true) throws -> [String:Any] {
            let req=try ReferencePlan(name:name,transcript:text,sample:src).request(seconds:duration,consent:consent,output:out,root:root)
            return try JSONSerialization.jsonObject(with:req) as! [String:Any]
        }
        let p=try make("pocket-tts","private text")
        let m=try make("ming-tts-native","Sample words",30)
        precondition(p["voice"]==nil && p["reference"] as? [String:String]==["path":src.path])
        precondition(m["reference"] as? [String:String]==["path":src.path,"text":"Sample words"])
        for bad in [("kokoro-82m","",5.0,true),("pocket-tts","",4.99,true),("pocket-tts","",30.01,true),("pocket-tts","",5,false),("ming-tts-native"," ",5,true)] {
            let denied=try? make(bad.0,bad.1,bad.2,bad.3)
            precondition(denied==nil)
        }
        try Data([0,1]).write(to:out)
        let broken=try? wav(out,output:true)
        precondition(broken==nil)
        print("PASS original stereo Float32 equality, both request adapters, stock refusal, duration limits, consent, transcript and broken output")
    }
}
