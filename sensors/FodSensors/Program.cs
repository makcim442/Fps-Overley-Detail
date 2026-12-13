using System.Text.Json;
using LibreHardwareMonitor.Hardware;

namespace FodSensors;

sealed class UpdateVisitor : IVisitor
{
    public void VisitComputer(IComputer computer) => computer.Traverse(this);

    public void VisitHardware(IHardware hardware)
    {
        hardware.Update();
        foreach (var sub in hardware.SubHardware)
            sub.Accept(this);
    }

    public void VisitSensor(ISensor sensor) { }
    public void VisitParameter(IParameter parameter) { }
}

static class Program
{
    static double? PickTemperature(IEnumerable<ISensor> sensors, params string[] preferred)
    {
        var list = sensors.Where(s => s.SensorType == SensorType.Temperature && s.Value.HasValue).ToList();
        foreach (var token in preferred)
        {
            var hit = list.FirstOrDefault(s => s.Name.Contains(token, StringComparison.OrdinalIgnoreCase));
            if (hit != null) return Math.Round(hit.Value!.Value, 1);
        }
        return list.Count == 0 ? null : Math.Round(list.Max(s => s.Value!.Value), 1);
    }

    static double? PickPower(IEnumerable<ISensor> sensors, params string[] preferred)
    {
        var list = sensors.Where(s => s.SensorType == SensorType.Power && s.Value.HasValue).ToList();
        foreach (var token in preferred)
        {
            var hit = list.FirstOrDefault(s => s.Name.Contains(token, StringComparison.OrdinalIgnoreCase));
            if (hit != null) return Math.Round(hit.Value!.Value, 1);
        }
        return null;
    }

    static double? PickVoltage(IEnumerable<ISensor> sensors, params string[] preferred)
    {
        var list = sensors
            .Where(s => s.SensorType == SensorType.Voltage && s.Value.HasValue)
            .Where(s => s.Value!.Value is > 0.05f and < 5.0f)
            .ToList();
        foreach (var token in preferred)
        {
            var hit = list.FirstOrDefault(s => s.Name.Contains(token, StringComparison.OrdinalIgnoreCase));
            if (hit != null) return Math.Round(hit.Value!.Value, 2);
        }
        return null;
    }

    static double? PickMemoryClock(IEnumerable<ISensor> sensors)
    {
        var hit = sensors
            .Where(s => s.SensorType == SensorType.Clock && s.Value.HasValue && s.Value.Value > 0)
            .OrderByDescending(s => s.Name.Contains("Memory", StringComparison.OrdinalIgnoreCase))
            .ThenByDescending(s => s.Name.Contains("VRAM", StringComparison.OrdinalIgnoreCase))
            .FirstOrDefault(s =>
                s.Name.Contains("Memory", StringComparison.OrdinalIgnoreCase) ||
                s.Name.Contains("VRAM", StringComparison.OrdinalIgnoreCase));
        return hit is null ? null : Math.Round(hit.Value!.Value);
    }

    static double? PickVramTemperature(IEnumerable<ISensor> sensors)
    {
        var list = sensors
            .Where(s => s.SensorType == SensorType.Temperature && s.Value.HasValue)
            .Where(s => s.Value!.Value is > 0 and < 130)
            .ToList();
        foreach (var token in new[] { "GPU Memory Junction", "Memory Junction", "GPU Memory", "VRAM", "Memory" })
        {
            var hit = list.FirstOrDefault(s => s.Name.Contains(token, StringComparison.OrdinalIgnoreCase));
            if (hit != null) return Math.Round(hit.Value!.Value, 1);
        }
        return null;
    }

    static ISensor? PickSmallData(IEnumerable<ISensor> sensors, params string[] preferred)
    {
        var list = sensors.Where(s => s.SensorType == SensorType.SmallData && s.Value.HasValue).ToList();
        foreach (var token in preferred)
        {
            var hit = list.FirstOrDefault(s => s.Name.Contains(token, StringComparison.OrdinalIgnoreCase));
            if (hit != null) return hit;
        }
        return null;
    }

    static (double? Used, double? Total) PickVram(IEnumerable<ISensor> sensors)
    {
        var usedSensor = PickSmallData(sensors,
            "GPU Memory Used", "D3D Dedicated Memory Used", "Dedicated Memory Used");
        var totalSensor = PickSmallData(sensors,
            "GPU Memory Total", "D3D Dedicated Memory Total", "Dedicated Memory Total");
        double? rawUsed = usedSensor?.Value;
        double? rawTotal = totalSensor?.Value;
        if (rawUsed is null && rawTotal is null) return (null, null);

        // LHM reports video memory in MB, but normalize bytes/KB to MB just in case.
        double reference = rawTotal ?? rawUsed ?? 0;
        double divisor = reference >= 1_000_000_000 ? 1024.0 * 1024.0
                       : reference >= 1_000_000 ? 1024.0
                       : 1.0;
        double? used = rawUsed is double u ? Math.Round(u / divisor, 0) : null;
        double? total = rawTotal is double t ? Math.Round(t / divisor, 0) : null;
        if (used is < 1) used = null;
        if (total is < 1) total = null;
        return (used, total);
    }

    static int Main()
    {
        var computer = new Computer
        {
            IsCpuEnabled = true,
            IsGpuEnabled = true,
        };

        try
        {
            computer.Open();
            var visitor = new UpdateVisitor();
            computer.Accept(visitor);
            if (Environment.GetEnvironmentVariable("FOD_SENSORS_DUMP") == "1")
            {
                foreach (var h in computer.Hardware)
                {
                    Console.Error.WriteLine($"HARDWARE {h.HardwareType} {h.Name}");
                    foreach (var s in h.Sensors)
                        Console.Error.WriteLine($"  {s.SensorType} | {s.Name} | {s.Value}");
                    foreach (var sub in h.SubHardware)
                    {
                        Console.Error.WriteLine($"  SUB {sub.HardwareType} {sub.Name}");
                        foreach (var s in sub.Sensors)
                            Console.Error.WriteLine($"    {s.SensorType} | {s.Name} | {s.Value}");
                    }
                }
            }
            while (true)
            {
                computer.Accept(visitor);

                var cpuHardware = computer.Hardware.Where(h => h.HardwareType == HardwareType.Cpu).ToList();
                var cpuSensors = cpuHardware.SelectMany(h => h.Sensors).ToList();
                double? cpuTemp = PickTemperature(cpuSensors, "CPU Package", "Tctl", "Tdie", "Core Max");
                if (cpuTemp is < 20 or > 110) cpuTemp = null;
                double? cpuPower = PickPower(cpuSensors, "Package", "PPT", "CPU Package");
                // Use the raw core clock (Core #N), not the effective one
                // (Core #N (Effective)): the effective clock drops to 1-2 GHz at idle
                // and lowers the average, while Task Manager shows a 4+ GHz boost.
                var cpuClocks = cpuSensors
                    .Where(s => s.SensorType == SensorType.Clock && s.Value.HasValue &&
                                s.Name.StartsWith("Core #", StringComparison.OrdinalIgnoreCase) &&
                                !s.Name.Contains("(Effective)", StringComparison.OrdinalIgnoreCase))
                    .Select(s => (double)Math.Round(s.Value!.Value))
                    .ToList();

                var gpuHardware = computer.Hardware
                    .Where(h => h.HardwareType is HardwareType.GpuAmd or HardwareType.GpuNvidia or HardwareType.GpuIntel)
                    .OrderByDescending(h => h.HardwareType != HardwareType.GpuIntel)
                    .ToList();
                var gpu = gpuHardware.FirstOrDefault();
                var gpuSensors = gpu?.Sensors.ToList() ?? new List<ISensor>();
                double? gpuTemp = PickTemperature(gpuSensors, "GPU Core", "GPU Temperature");
                double? hotspot = PickTemperature(gpuSensors, "GPU Hot Spot", "Hot Spot", "Junction");
                double? gpuClock = gpuSensors
                    .Where(s => s.SensorType == SensorType.Clock && s.Value.HasValue)
                    .OrderByDescending(s => s.Name.Contains("Core", StringComparison.OrdinalIgnoreCase))
                    .Select(s => (double?)Math.Round(s.Value!.Value))
                    .FirstOrDefault();
                double? gpuPower = PickPower(gpuSensors, "GPU Package", "GPU Power", "Board Power", "PPT");
                double? gpuMemoryClock = PickMemoryClock(gpuSensors);
                double? gpuVramTemp = PickVramTemperature(gpuSensors);
                double? gpuVoltage = PickVoltage(gpuSensors,
                    "GPU Core Voltage", "GPU Core", "GPU Voltage", "VDDC", "VDDGFX");
                var (vramUsed, vramTotal) = PickVram(gpuSensors);

                var payload = new
                {
                    schema = 2,
                    cpu_temp_c = cpuTemp,
                    cpu_power_w = cpuPower,
                    cpu_clocks_mhz = cpuClocks,
                    gpu_temp_c = gpuTemp,
                    gpu_hotspot_c = hotspot,
                    gpu_clock_mhz = gpuClock,
                    gpu_memory_clock_mhz = gpuMemoryClock,
                    gpu_power_w = gpuPower,
                    gpu_voltage_v = gpuVoltage,
                    gpu_vram_used_mb = vramUsed,
                    gpu_vram_total_mb = vramTotal,
                    gpu_vram_temp_c = gpuVramTemp,
                };
                Console.WriteLine(JsonSerializer.Serialize(payload));
                Console.Out.Flush();
                Thread.Sleep(1000);
            }
        }
        catch (Exception ex)
        {
            Console.Error.WriteLine(ex.Message);
            return 1;
        }
        finally
        {
            computer.Close();
        }
    }
}
