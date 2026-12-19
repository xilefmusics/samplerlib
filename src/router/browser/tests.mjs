import assert from "node:assert/strict"
import { test } from "node:test"
import { canPrompt, canSwitch, channelLimit, outputs, promptOutput, Sink } from "./browser.js"

test("the worklet preserves eight discrete channels across block boundaries", async () => {
    let Processor
    const messages = []
    globalThis.AudioWorkletProcessor = class {
        port = { postMessage: message => messages.push(message) }
    }
    globalThis.registerProcessor = (_, implementation) => Processor = implementation
    await import("./processor.js")
    const node = new Processor()
    const output = () => Array.from({ length: 8 }, () => new Float32Array(2))
    for (const start of [0, 8, 16]) {
        node.port.onmessage({ data: Float32Array.from({ length: 8 }, (_, i) => start + i) })
    }
    const first = output()
    const second = output()
    node.process([], [first])
    node.process([], [second])
    node.process([], [output()])
    for (let i = 0; i < 8; i++) {
        assert.deepEqual([...first[i]], [i, 8 + i])
        assert.deepEqual([...second[i]], [16 + i, 0])
    }
    assert.deepEqual(messages, ["refill", "refill", "refill", "underrun"])
})

test("only permitted output devices are offered when sink switching exists", async () => {
    const device = { kind: "audiooutput", deviceId: "usb" }
    navigator.mediaDevices = {
        enumerateDevices: async () => [device, { kind: "audioinput", deviceId: "mic" },
            { kind: "audiooutput", deviceId: "" }, { kind: "audiooutput", deviceId: "default" }],
        selectAudioOutput: async () => device,
    }
    assert.equal(canSwitch(), false)
    assert.deepEqual(await outputs(), [])
    assert.equal(canPrompt(), false)
    await assert.rejects(promptOutput())
    let closed = 0
    globalThis.AudioContext = class {
        destination = { maxChannelCount: 2 }
        async setSinkId(id) {
            assert.equal(id, "usb")
            this.destination.maxChannelCount = 8
        }
        close() { closed++ }
    }
    assert.equal(canPrompt(), true)
    assert.deepEqual(await outputs(), [device])
    assert.equal(await promptOutput(), device)
    assert.equal(await channelLimit("", 48000), 2)
    assert.equal(await channelLimit("usb", 48000), 8)
    assert.equal(closed, 2)
    const sink = new Sink(48000)
    assert.equal(await sink.prepare("usb", 9, ""), 0)
    sink.close()
    assert.equal(closed, 3)
})

test("media element switching is limited to stereo and respects denial", async () => {
    globalThis.AudioContext = class {
        createMediaStreamDestination() { return { stream: {} } }
        close() {}
    }
    globalThis.Audio = globalThis.HTMLMediaElement = class {
        async setSinkId(id) {
            if (id === "denied") throw new Error("Permission denied")
        }
        pause() {}
    }
    assert.equal(await channelLimit("usb", 48000), 2)
    await assert.rejects(channelLimit("denied", 48000), /Permission denied/)
})
