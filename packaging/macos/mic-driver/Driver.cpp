// monkvm virtual microphone for macOS (AudioServerPlugIn).
//
// The monkvm agent receives the Windows headset microphone over the
// network, decrypts it and hands raw PCM (48 kHz, mono, signed 16-bit,
// little endian) to this driver, which plays it as microphone input.
//
// Transport (loopback UDP, driver is the client):
//   The driver runs inside coreaudiod's sandbox, where an AudioServerPlugIn
//   may reliably open *outgoing* connections only (that is what
//   AudioServerPlugIn_Network allows; listening sockets were silently
//   dead).  So the driver connects to the agent at 127.0.0.1:24815 and
//   says hello twice a second; the agent answers on that same connection.
//
//   driver -> agent  "MKVH" u32 version, u32 running, u32 packets,
//                    u32 reads, u32 peak (0..100), u32 underruns,
//                    u32 queued frames                      (stats)
//   agent  -> driver "MKVP" + PCM s16le mono 48 kHz          (audio)
//                    "MKVN" + UTF-8 name                     (device name)
//
// The device takes the name of the microphone used on Windows (sent by the
// agent, kept in the plug-in's storage so it survives a reboot).
//
// Built on libASPL (MIT).  Idle cost: one thread waking 5x a second.

#include <aspl/Driver.hpp>

#include <CoreAudio/AudioServerPlugIn.h>

#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

#include <atomic>
#include <chrono>
#include <cstring>
#include <deque>
#include <mutex>
#include <string>
#include <thread>

namespace {

constexpr const char* AgentAddr = "127.0.0.1";
constexpr unsigned short AgentPort = 24815;
constexpr UInt32 Version = 2;
constexpr UInt32 SampleRate = 48000;
constexpr UInt32 ChannelCount = 1;
constexpr size_t TargetFrames = SampleRate * 30 / 1000; // start after 30 ms
constexpr size_t MaxFrames = SampleRate * 200 / 1000;   // drop above 200 ms
constexpr const char* DefaultName = "monkvm Mikrofon";

class MicDevice : public aspl::Device
{
public:
    MicDevice(std::shared_ptr<const aspl::Context> context, const aspl::DeviceParameters& params)
        : aspl::Device(std::move(context), params)
    {
    }

    std::string GetName() const override
    {
        std::lock_guard<std::mutex> lock(nameMutex_);
        return name_;
    }

    // true if it changed
    bool SetName(const std::string& name)
    {
        {
            std::lock_guard<std::mutex> lock(nameMutex_);
            if (name.empty() || name == name_) {
                return false;
            }
            name_ = name;
        }
        NotifyPropertyChanged(kAudioObjectPropertyName);
        return true;
    }

private:
    mutable std::mutex nameMutex_;
    std::string name_ = DefaultName;
};

class Bridge : public aspl::ControlRequestHandler,
               public aspl::IORequestHandler,
               public aspl::DriverRequestHandler
{
public:
    void Attach(std::shared_ptr<MicDevice> device, std::shared_ptr<aspl::Storage> storage)
    {
        device_ = device;
        storage_ = storage;
    }

    ~Bridge() override
    {
        alive_ = false;
        if (thread_.joinable()) {
            thread_.join();
        }
    }

    // Driver initialized: storage works now; start talking to the agent.
    OSStatus OnInitialize() override
    {
        if (auto storage = storage_.lock()) {
            auto [name, ok] = storage->ReadString("name");
            if (ok && !name.empty()) {
                if (auto device = device_.lock()) {
                    device->SetName(name);
                }
            }
        }
        if (!thread_.joinable()) {
            thread_ = std::thread([this] { Run(); });
        }
        return kAudioHardwareNoError;
    }

    OSStatus OnStartIO() override
    {
        std::lock_guard<std::mutex> lock(mutex_);
        queue_.clear();
        primed_ = false;
        running_ = true;
        return kAudioHardwareNoError;
    }

    void OnStopIO() override
    {
        running_ = false;
        std::lock_guard<std::mutex> lock(mutex_);
        queue_.clear();
        primed_ = false;
    }

    void OnReadClientInput(const std::shared_ptr<aspl::Client>&,
        const std::shared_ptr<aspl::Stream>&,
        Float64,
        Float64,
        void* bytes,
        UInt32 bytesCount) override
    {
        SInt16* out = static_cast<SInt16*>(bytes);
        const UInt32 n = bytesCount / sizeof(SInt16);
        UInt32 peak = 0;
        bool under = false;
        {
            std::lock_guard<std::mutex> lock(mutex_);
            if (!primed_ && queue_.size() >= TargetFrames) {
                primed_ = true;
            }
            for (UInt32 i = 0; i < n; i++) {
                if (primed_ && !queue_.empty()) {
                    out[i] = queue_.front();
                    queue_.pop_front();
                    const UInt32 a = static_cast<UInt32>(out[i] < 0 ? -static_cast<int>(out[i]) : out[i]);
                    if (a > peak) {
                        peak = a;
                    }
                } else {
                    out[i] = 0;
                    if (primed_) {
                        primed_ = false; // underrun: re-prime
                        under = true;
                    }
                }
            }
        }
        reads_++;
        if (under) {
            underruns_++;
        }
        const UInt32 p = peak * 100 / 32768;
        UInt32 cur = peak_.load();
        while (p > cur && !peak_.compare_exchange_weak(cur, p)) {
        }
    }

private:
    int Connect()
    {
        int s = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
        if (s < 0) {
            return -1;
        }
        timeval tv{0, 200000};
        setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
        sockaddr_in addr{};
        addr.sin_family = AF_INET;
        addr.sin_port = htons(AgentPort);
        inet_pton(AF_INET, AgentAddr, &addr.sin_addr);
        if (connect(s, reinterpret_cast<sockaddr*>(&addr), sizeof(addr)) != 0) {
            close(s);
            return -1;
        }
        return s;
    }

    void Hello(int s)
    {
        UInt32 v[7] = {
            Version,
            running_ ? 1u : 0u,
            packets_.load(),
            reads_.load(),
            peak_.exchange(0),
            underruns_.load(),
            0,
        };
        {
            std::lock_guard<std::mutex> lock(mutex_);
            v[6] = static_cast<UInt32>(queue_.size());
        }
        unsigned char b[4 + sizeof(v)];
        memcpy(b, "MKVH", 4);
        for (size_t i = 0; i < 7; i++) {
            const UInt32 x = v[i];
            b[4 + i * 4 + 0] = x & 0xff;
            b[4 + i * 4 + 1] = (x >> 8) & 0xff;
            b[4 + i * 4 + 2] = (x >> 16) & 0xff;
            b[4 + i * 4 + 3] = (x >> 24) & 0xff;
        }
        send(s, b, sizeof(b), MSG_DONTWAIT);
    }

    void Run()
    {
        unsigned char buf[8192];
        int s = -1;
        auto last = std::chrono::steady_clock::now() - std::chrono::seconds(1);
        while (alive_) {
            if (s < 0) {
                s = Connect();
                if (s < 0) {
                    std::this_thread::sleep_for(std::chrono::seconds(1));
                    continue;
                }
            }
            const auto now = std::chrono::steady_clock::now();
            if (now - last >= std::chrono::milliseconds(500)) {
                last = now;
                Hello(s);
            }
            const ssize_t r = recv(s, buf, sizeof(buf), 0);
            if (r < 4) {
                // timeout, or nobody listening yet (ECONNREFUSED): keep going
                continue;
            }
            if (memcmp(buf, "MKVP", 4) == 0) {
                packets_++;
                if (!running_) {
                    continue;
                }
                const size_t n = (static_cast<size_t>(r) - 4) / 2;
                std::lock_guard<std::mutex> lock(mutex_);
                for (size_t i = 0; i < n; i++) {
                    const unsigned char* p = buf + 4 + i * 2;
                    queue_.push_back(static_cast<SInt16>(p[0] | (p[1] << 8)));
                }
                if (queue_.size() > MaxFrames) {
                    queue_.erase(queue_.begin(), queue_.begin() + (queue_.size() - TargetFrames));
                }
            } else if (memcmp(buf, "MKVN", 4) == 0) {
                std::string name(reinterpret_cast<char*>(buf + 4), static_cast<size_t>(r) - 4);
                if (auto device = device_.lock()) {
                    if (device->SetName(name)) {
                        if (auto storage = storage_.lock()) {
                            storage->WriteString("name", name);
                        }
                    }
                }
            }
        }
        if (s >= 0) {
            close(s);
        }
    }

    std::weak_ptr<MicDevice> device_;
    std::weak_ptr<aspl::Storage> storage_;
    std::atomic<bool> alive_{true};
    std::atomic<bool> running_{false};
    std::atomic<UInt32> packets_{0};
    std::atomic<UInt32> reads_{0};
    std::atomic<UInt32> peak_{0};
    std::atomic<UInt32> underruns_{0};
    std::thread thread_;
    std::mutex mutex_;
    std::deque<SInt16> queue_;
    bool primed_ = false;
};

std::shared_ptr<aspl::Driver> CreateDriver()
{
    auto context = std::make_shared<aspl::Context>();

    aspl::DeviceParameters params;
    params.Name = DefaultName;
    params.Manufacturer = "monkvm";
    params.DeviceUID = "com.monkvm.mic.device";
    params.ModelUID = "com.monkvm.mic.model";
    params.SampleRate = SampleRate;
    params.ChannelCount = ChannelCount;

    auto device = std::make_shared<MicDevice>(context, params);
    device->AddStreamWithControlsAsync(aspl::Direction::Input);

    static auto bridge = std::make_shared<Bridge>();
    device->SetControlHandler(bridge);
    device->SetIOHandler(bridge);

    auto plugin = std::make_shared<aspl::Plugin>(context);
    plugin->AddDevice(device);

    auto driver = std::make_shared<aspl::Driver>(context, plugin);
    bridge->Attach(device, driver->GetStorage());
    driver->SetDriverHandler(bridge);
    return driver;
}

} // namespace

extern "C" void* MonkvmMicEntryPoint(CFAllocatorRef, CFUUIDRef typeUUID)
{
    if (!CFEqual(typeUUID, kAudioServerPlugInTypeUUID)) {
        return nullptr;
    }
    static std::shared_ptr<aspl::Driver> driver = CreateDriver();
    return driver->GetReference();
}
